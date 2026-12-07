using System.Collections.Concurrent;
using Crossdock.Contracts;
using Crossdock.Infrastructure.ChangeLog;
using Crossdock.Messaging.Broker;
using Crossdock.Messaging.Data;
using Crossdock.Messaging.Data.Entities;
using Crossdock.Messaging.Exchanges;
using Crossdock.Messaging.Groups.Priority;
using Crossdock.Messaging.Storage;
using Crossdock.Messaging.Topics;
using Microsoft.EntityFrameworkCore;
using Microsoft.Extensions.DependencyInjection;
using Microsoft.Extensions.Logging;

namespace Crossdock.Messaging.Scheduling;

/// <summary>The scheduler's settings: how many partitions the delay log has (fixed when it is created).</summary>
internal sealed record SchedulerOptions(int DelayPartitions = 1);

/// <summary>A message waiting in the delay log, as the in-memory time index holds it (its value stays on disk).</summary>
internal sealed record PendingSchedule(
    Guid Id, TargetKind Kind, Guid TargetId, long DueMs, long ScheduledAtMs, string ScheduledBy, Guid DelayPartitionId, long DelayOffset,
    byte[]? Key, long? TtlMs, PriorityLane? Lane);

/// <summary>
/// Delayed and scheduled delivery (MSG 7). A scheduled message waits in the delay log (<see cref="DelayFormat"/>); an
/// in-memory time index, rebuilt from the log at startup, finds the messages due, and one <see cref="DueTimer"/> on the
/// broker's clock wakes the release at the earliest due time.
/// </summary>
/// <remarks>
/// <para>A release is three durable steps per batch of due messages:</para>
/// <list type="number">
/// <item>an intent record per message: where its target's partitions end now;</item>
/// <item>the publish to the target, with <c>__delay.released-from</c> (the message's delay-log position) on the message;</item>
/// <item>a released tombstone per message (and a tombstone of its intent).</item>
/// </list>
/// <para>
/// After a crash, a message with an intent but no tombstone is looked for in its target from the intent's ends: found, it
/// was published, and only its tombstone is written; not found, it is released again. The same search runs when a release
/// that failed part-way (an I/O error after its intents were written) is retried in the same process: the intents written
/// are kept in memory until their tombstones are, and a message whose marker is found is not published again. So it is
/// delivered once, at or after its time. A cancel writes a cancelled tombstone; releases and cancels hold one gate, so a
/// message is either released or cancelled, never both. The audit (messaging_schedule_actions) follows the log, batched;
/// startup writes any row a crash lost, and an outcome known only in memory answers cancel until its row is written.
/// </para>
/// </remarks>
internal sealed partial class MessageScheduler : IAsyncDisposable
{
    /// <summary>The delay log's topic.</summary>
    public const string TopicName = TopicNames.ReservedPrefix + "delay";

    /// <summary>The actor of the broker's releases.</summary>
    public const string Actor = "system";

    /// <summary>The most messages one release pass handles.</summary>
    public const int MaxBatch = 512;

    /// <summary>How long a release that failed (an I/O error) waits before it tries again.</summary>
    public static readonly TimeSpan RetryDelay = TimeSpan.FromSeconds(1);

    /// <summary>The delay log: compacted by schedule id, every append on disk before it is acknowledged, no time or size retention.</summary>
    public static LogConfig Config { get; } = LogConfig.Default with
    {
        CleanupPolicy = CleanupPolicy.Compact,
        RetentionMs = long.MaxValue,
        RetentionBytes = null,
        FsyncPolicy = FsyncPolicy.BeforeAcknowledgement,
    };

    private readonly MessageBroker _topics;
    private readonly ExchangeBroker _exchanges;
    private readonly IServiceScopeFactory _scopes;
    private readonly ScheduleAudit _audit;
    private readonly ISchedulingProbe _probe;
    private readonly TimeProvider _time;
    private readonly SchedulerOptions _options;
    private readonly ILogger<MessageScheduler> _logger;

    private readonly DueIndex<PendingSchedule> _index = new();
    private readonly SemaphoreSlim _gate = new(1, 1);
    private readonly SemaphoreSlim _startLock = new(1, 1);
    private readonly SemaphoreSlim _wake = new(0, int.MaxValue);
    private readonly CancellationTokenSource _stop = new();
    private readonly ConcurrentDictionary<Guid, DelayOutcome> _recent = new();

    /// <summary>
    /// Release intents written by this process whose tombstones are not written yet (a release failed after step 1), by
    /// schedule id. A retry searches the target for the marker before it publishes again. Read and written under the gate.
    /// </summary>
    private readonly Dictionary<Guid, ReleaseIntent> _outstanding = [];
    private readonly ConcurrentDictionary<Guid, string> _topicNames = new();
    private readonly DueTimer _timer;

    private TopicLog? _log;
    private Task? _loop;
    private volatile bool _started;
    private int _signalled;
    private volatile bool _releasing;
    private TaskCompletionSource _pass = NewPass();
    private long _released;
    private long _cancelled;
    private long _failed;
    private long _recoveredFromMarker;

    public MessageScheduler(
        MessageBroker topics, ExchangeBroker exchanges, IServiceScopeFactory scopes, ScheduleAudit audit, ISchedulingProbe probe,
        TimeProvider time, SchedulerOptions options, ILogger<MessageScheduler> logger)
    {
        _topics = topics;
        _exchanges = exchanges;
        _scopes = scopes;
        _audit = audit;
        _probe = probe;
        _time = time;
        _options = options;
        _logger = logger;
        _timer = new DueTimer(time, Wake);
    }

    /// <summary>How many messages wait.</summary>
    public int PendingCount
    {
        get
        {
            _gate.Wait();
            try
            {
                return _index.Count;
            }
            finally
            {
                _gate.Release();
            }
        }
    }

    /// <summary>How many messages were released since startup (failed releases included).</summary>
    public long Released => Interlocked.Read(ref _released);

    /// <summary>How many releases failed since startup (target gone or unroutable).</summary>
    public long FailedReleases => Interlocked.Read(ref _failed);

    /// <summary>How many messages were cancelled since startup.</summary>
    public long Cancelled => Interlocked.Read(ref _cancelled);

    /// <summary>How many in-doubt releases startup found already published (their marker in the target).</summary>
    public long RecoveredFromMarker => Interlocked.Read(ref _recoveredFromMarker);

    /// <summary>The delay log; null until the first message is scheduled (it is created then).</summary>
    public TopicLog? DelayLog => _log;

    /// <summary>How long the startup rebuild of the time index took (on the broker's clock); zero when there was no delay log.</summary>
    public TimeSpan RebuildDuration { get; private set; }

    /// <summary>The timer's due time (Unix ms), or null when it is not armed.</summary>
    public long? ArmedMs => _timer.ArmedMs;

    private long NowMs => _time.GetUtcNow().ToUnixTimeMilliseconds();

    // ---- Startup ----

    /// <summary>
    /// Opens the delay log (it is created with the first scheduled message), rebuilds the time index from it, settles the
    /// releases a crash interrupted, writes any audit row a crash lost, and starts the release. Runs once; every command
    /// waits for it.
    /// </summary>
    public async Task EnsureStartedAsync(CancellationToken cancellationToken = default)
    {
        if (_started)
            return;
        await _startLock.WaitAsync(cancellationToken);
        try
        {
            if (_started)
                return;
            await _exchanges.EnsureInitializedAsync(cancellationToken);
            _log = await _topics.GetTopicAsync(TopicName, cancellationToken);
            if (_log is not null)
            {
                var started = _time.GetTimestamp();
                var rebuild = await RebuildAsync(_log, cancellationToken);
                RebuildDuration = _time.GetElapsedTime(started);
                LogRebuilt(_logger, _index.Count, rebuild.Outcomes, rebuild.Intents, RebuildDuration.TotalMilliseconds);
            }

            _loop = Task.Run(RunAsync);
            _started = true;
            if (_index.EarliestDueMs is { } earliest)
                _timer.ArmAt(earliest);
        }
        finally
        {
            _startLock.Release();
        }
    }

    /// <summary>The delay log, created (one transaction, by the broker) when the first message is scheduled.</summary>
    private async Task<TopicLog> GetOrCreateLogAsync(CancellationToken cancellationToken)
    {
        if (_log is { } existing)
            return existing;
        await _startLock.WaitAsync(cancellationToken);
        try
        {
            return _log ??= await CreateLogAsync(cancellationToken);
        }
        finally
        {
            _startLock.Release();
        }
    }

    private async Task<TopicLog> CreateLogAsync(CancellationToken cancellationToken)
    {
        if (await _topics.GetTopicAsync(TopicName, cancellationToken) is { } open)
            return open;
        if (_options.DelayPartitions < 1)
            throw new InvalidOperationException($"The delay log needs at least one partition; {_options.DelayPartitions} is configured.");

        await using var scope = _scopes.CreateAsyncScope();
        scope.ServiceProvider.GetRequiredService<ActorContext>().Set(Actor);
        var staged = scope.ServiceProvider.GetRequiredService<TopicCommands>().Stage(
            new CreateTopic(TopicName, Config, _options.DelayPartitions, new PartitionBounds(_options.DelayPartitions, _options.DelayPartitions)));
        if (staged.IsFailure)
            throw new InvalidOperationException($"Creating the delay log failed: {staged.Error.Message}");
        await scope.ServiceProvider.GetRequiredService<MessagingDbContext>().SaveChangesAsync(cancellationToken);
        LogCreated(_logger, TopicName, _options.DelayPartitions);
        return await _topics.GetTopicAsync(TopicName, cancellationToken) ?? throw new InvalidOperationException("The delay log was not created.");
    }

    private sealed record RebuildReport(int Outcomes, int Intents);

    private async Task<RebuildReport> RebuildAsync(TopicLog log, CancellationToken cancellationToken)
    {
        var schedules = new Dictionary<Guid, (PendingSchedule Entry, int Partition)>();
        var outcomes = new Dictionary<Guid, DelayOutcome>();
        var intents = new Dictionary<Guid, ReleaseIntent?>();
        var partitionIndex = 0;
        foreach (var info in log.Layout.Partitions)
        {
            if (log.Handle(info.Id)?.Log is not { } partition)
                continue;
            foreach (var record in ReadAll(partition, partition.LogStartOffset))
            {
                var (type, id) = DelayFormat.Classify(record);
                switch (type)
                {
                    case DelayRecordType.Schedule:
                        var envelope = DelayFormat.DecodeSchedule(record);
                        schedules[id] = (Pending(envelope, info.Id, record.Offset), partitionIndex);
                        outcomes.Remove(id);
                        break;
                    case DelayRecordType.Intent:
                        intents[id] = record.IsTombstone ? null : DelayFormat.DecodeIntent(record);
                        break;
                    default:
                        schedules.Remove(id);
                        outcomes[id] = DelayFormat.DecodeOutcome(record);
                        break;
                }
            }

            partitionIndex++;
        }

        // Releases a crash interrupted: published (the marker is in the target) or not (released again when due).
        var settled = new List<AppendRecord>();
        var reconcile = new List<ScheduleAuditRow>();
        foreach (var (id, intent) in intents)
        {
            if (intent is null)
                continue;
            if (schedules.TryGetValue(id, out var pending) && await FindMarkerAsync(intent, pending.Entry, cancellationToken))
            {
                var outcome = Outcome(pending.Entry, DelayRecordType.Released, Actor, NowMs, null);
                settled.Add(DelayFormat.Outcome(outcome));
                schedules.Remove(id);
                outcomes[id] = outcome;
                Interlocked.Increment(ref _recoveredFromMarker);
                LogRecoveredFromMarker(_logger, id);
            }

            settled.Add(DelayFormat.IntentDone(id));
        }

        if (settled.Count > 0)
            await AppendAsync(log, settled);

        foreach (var (entry, _) in schedules.Values.OrderBy(s => s.Entry.ScheduledAtMs).ThenBy(s => s.Partition).ThenBy(s => s.Entry.DelayOffset))
        {
            _index.Add(entry.Id, entry.DueMs, entry);
            reconcile.Add(ScheduledRowOf(entry));
        }

        foreach (var outcome in outcomes.Values)
        {
            reconcile.Add(new ScheduledRow(outcome.Id, outcome.ScheduledBy, outcome.ScheduledAtMs, outcome.Kind, outcome.TargetId, outcome.DueMs, outcome.DelayPartitionId, outcome.DelayOffset));
            reconcile.Add(EndRow(outcome));
        }

        var written = await _audit.WriteNowAsync(reconcile, cancellationToken);
        if (written > 0)
            LogReconciled(_logger, written);
        return new RebuildReport(outcomes.Count, intents.Count);
    }

    /// <summary>True when the target holds the message's release marker after the intent's ends (it was published).</summary>
    private async Task<bool> FindMarkerAsync(ReleaseIntent intent, PendingSchedule entry, CancellationToken cancellationToken)
    {
        var target = await TopicOfAsync(intent.TargetTopicId, cancellationToken);
        if (target is null)
            return false;
        var ends = intent.Ends.ToDictionary(e => e.PartitionId, e => e.EndOffset);
        foreach (var handle in target.Handles)
        {
            if (handle.Log is not { } partition)
                continue;
            var from = Math.Max(partition.LogStartOffset, ends.GetValueOrDefault(handle.Id, 0));
            foreach (var record in ReadAll(partition, from))
            {
                if (DelayFormat.ReleasedFromOf(record.Headers) is { } marker && marker.PartitionId == entry.DelayPartitionId && marker.Offset == entry.DelayOffset)
                    return true;
            }
        }

        return false;
    }

    // ---- Schedule ----

    /// <summary>Writes the message to the delay log (on disk before this returns) and adds it to the time index.</summary>
    public async Task<Result<Scheduled, SchedulingError>> ScheduleAsync(ScheduledEnvelope envelope, CancellationToken cancellationToken = default)
    {
        await EnsureStartedAsync(cancellationToken);
        var log = await GetOrCreateLogAsync(cancellationToken);
        var result = await log.PublishAsync([DelayFormat.Schedule(envelope)], cancellationToken);
        if (result.IsFailure)
        {
            return result.Error.Code == PublishErrorCode.RecordTooLarge
                ? Result<Scheduled, SchedulingError>.Failure(new SchedulingError(SchedulingErrorCode.RecordTooLarge, $"The message does not fit the delay log: {result.Error.Message}"))
                : throw new InvalidOperationException($"Writing to the delay log failed: {result.Error.Message}");
        }

        var position = result.Value.Positions[0];
        var entry = new PendingSchedule(
            envelope.Id, envelope.Kind, envelope.TargetId, envelope.DueMs, envelope.ScheduledAtMs, envelope.Actor, position.PartitionId, position.Offset,
            envelope.Key, envelope.TtlMs, envelope.Lane);
        await _gate.WaitAsync(CancellationToken.None);
        try
        {
            _index.Add(entry.Id, entry.DueMs, entry);
        }
        finally
        {
            _gate.Release();
        }

        _audit.Enqueue(ScheduledRowOf(entry));
        _timer.ArmAt(entry.DueMs);
        return Result<Scheduled, SchedulingError>.Success(new Scheduled(entry.Id, DateTimeOffset.FromUnixTimeMilliseconds(entry.DueMs)));
    }

    // ---- Cancel, list, inspect ----

    /// <summary>Cancels a waiting message: a cancelled tombstone in the delay log (on disk), then its audit row.</summary>
    public async Task<Result<ScheduleInfo, SchedulingError>> CancelAsync(Guid id, string actor, CancellationToken cancellationToken = default)
    {
        await EnsureStartedAsync(cancellationToken);
        DelayOutcome outcome;
        await _gate.WaitAsync(cancellationToken);
        try
        {
            if (!_index.TryGet(id, out _, out var entry))
            {
                var ended = await EndedAsync(id, cancellationToken);
                return ended switch
                {
                    { State: ScheduleState.Released } => Fail(SchedulingErrorCode.AlreadyReleased, $"Scheduled message {id} was already released."),
                    { State: ScheduleState.Cancelled } => Fail(SchedulingErrorCode.AlreadyCancelled, $"Scheduled message {id} was already cancelled by {ended.EndedBy}."),
                    _ => Fail(SchedulingErrorCode.Unknown, $"No message was scheduled with id {id}."),
                };
            }

            // A release that failed part-way may have published it already: then it is released (its tombstone follows on
            // the retry), and the cancel is refused. Otherwise the cancel also closes the outstanding intent.
            var outstanding = _outstanding.TryGetValue(id, out var intent);
            if (outstanding && await FindMarkerAsync(intent!, entry, cancellationToken))
                return Fail(SchedulingErrorCode.AlreadyReleased, $"Scheduled message {id} was already released.");

            outcome = Outcome(entry, DelayRecordType.Cancelled, actor, NowMs, null);
            await AppendAsync(_log!, outstanding ? [DelayFormat.Outcome(outcome), DelayFormat.IntentDone(id)] : [DelayFormat.Outcome(outcome)]);
            _outstanding.Remove(id);
            _index.Remove(id);
            _recent[id] = outcome;
            Interlocked.Increment(ref _cancelled);
        }
        finally
        {
            _gate.Release();
        }

        await _probe.ReachedAsync(ISchedulingProbe.CancelWritten, cancellationToken);
        await _audit.WriteAsync(new CancelledRow(id, actor, outcome.AtMs));
        _recent.TryRemove(id, out _);
        LogCancelled(_logger, id, actor);
        return Result<ScheduleInfo, SchedulingError>.Success(Info(outcome));
    }

    /// <summary>The waiting messages, earliest due first.</summary>
    public async Task<IReadOnlyList<ScheduleInfo>> ListAsync(int limit, CancellationToken cancellationToken = default)
    {
        await EnsureStartedAsync(cancellationToken);
        await _gate.WaitAsync(cancellationToken);
        try
        {
            return [.. _index.Pending().Take(limit).Select(p => Info(p.Value))];
        }
        finally
        {
            _gate.Release();
        }
    }

    /// <summary>A scheduled message: waiting (from the index), or how it ended (from memory or the audit); null when unknown.</summary>
    public async Task<ScheduleInfo?> InspectAsync(Guid id, CancellationToken cancellationToken = default)
    {
        await EnsureStartedAsync(cancellationToken);
        await _gate.WaitAsync(cancellationToken);
        try
        {
            return _index.TryGet(id, out _, out var entry) ? Info(entry) : await EndedAsync(id, cancellationToken);
        }
        finally
        {
            _gate.Release();
        }
    }

    /// <summary>How a message that no longer waits ended: from memory (its row is not written yet) or the audit.</summary>
    private async Task<ScheduleInfo?> EndedAsync(Guid id, CancellationToken cancellationToken)
    {
        if (_recent.TryGetValue(id, out var recent))
            return Info(recent);

        await using var scope = _scopes.CreateAsyncScope();
        var db = scope.ServiceProvider.GetRequiredService<MessagingDbContext>();
        var actions = await db.ScheduleActions.AsNoTracking().Where(a => a.ScheduleId == id).ToListAsync(cancellationToken);
        var scheduled = actions.FirstOrDefault(a => a.ActionCode == ScheduleCodes.Scheduled);
        var end = actions.FirstOrDefault(a => a.ActionCode != ScheduleCodes.Scheduled);
        if (scheduled is null && end is null)
            return null;

        var detail = scheduled is null ? null : await db.ScheduledMessages.AsNoTracking().SingleOrDefaultAsync(m => m.ActionId == scheduled.Id, cancellationToken);
        var failure = end is { ActionCode: ScheduleCodes.Released }
            ? await db.ScheduleReleaseFailures.AsNoTracking().Where(f => f.ActionId == end.Id).Select(f => f.Reason).SingleOrDefaultAsync(cancellationToken)
            : null;
        return new ScheduleInfo(
            id,
            end?.ActionCode switch
            {
                ScheduleCodes.Released => ScheduleState.Released,
                ScheduleCodes.Cancelled => ScheduleState.Cancelled,
                _ => ScheduleState.Pending,
            },
            detail is null ? default : DelayFormat.ParseKind(detail.TargetKindCode),
            detail?.TargetId ?? Guid.Empty,
            detail is null ? default : new DateTimeOffset(DateTime.SpecifyKind(detail.DueAt, DateTimeKind.Utc)),
            scheduled is null ? default : new DateTimeOffset(DateTime.SpecifyKind(scheduled.At, DateTimeKind.Utc)),
            scheduled?.Actor ?? "",
            null,
            null,
            null,
            end?.Actor,
            end is null ? null : new DateTimeOffset(DateTime.SpecifyKind(end.At, DateTimeKind.Utc)),
            failure);
    }

    // ---- Release ----

    private void Wake()
    {
        if (Interlocked.Exchange(ref _signalled, 1) == 0)
            _wake.Release();
    }

    private async Task RunAsync()
    {
        try
        {
            while (true)
            {
                await _wake.WaitAsync(_stop.Token);
                Interlocked.Exchange(ref _signalled, 0);
                _releasing = true;
                try
                {
                    await ReleaseDueAsync();
                }
                catch (Exception e) when (e is IOException or InvalidOperationException or LogCorruptionException or DbUpdateException)
                {
                    LogReleaseFailed(_logger, e);
                    _timer.ArmAt(NowMs + (long)RetryDelay.TotalMilliseconds);
                }
                finally
                {
                    _releasing = false;
                    Interlocked.Exchange(ref _pass, NewPass()).TrySetResult();
                }
            }
        }
        catch (OperationCanceledException) when (_stop.IsCancellationRequested)
        {
        }
    }

    /// <summary>Releases every message due now, in batches, then arms the timer for the next one.</summary>
    private async Task ReleaseDueAsync()
    {
        while (!_stop.IsCancellationRequested)
        {
            await _gate.WaitAsync(_stop.Token);
            try
            {
                var due = _index.Due(NowMs, MaxBatch);
                if (due.Count == 0)
                {
                    if (_index.EarliestDueMs is { } next)
                        _timer.ArmAt(next);
                    return;
                }

                await ReleaseBatchAsync([.. due.Select(d => d.Value)]);
            }
            finally
            {
                _gate.Release();
            }
        }
    }

    private sealed class Release(PendingSchedule entry, ScheduledEnvelope? envelope)
    {
        public PendingSchedule Entry { get; } = entry;
        public ScheduledEnvelope? Envelope { get; } = envelope;
        public TopicLog? Topic { get; set; }
        public ExchangeState? Exchange { get; set; }
        public string RoutingKey { get; set; } = "";
        public TopicLog? MarkerLog { get; set; }
        public string? Failure { get; set; }

        /// <summary>An earlier attempt in this process published it: its marker is in the target, so only its tombstones are written.</summary>
        public bool AlreadyPublished { get; set; }
    }

    private async Task ReleaseBatchAsync(IReadOnlyList<PendingSchedule> due)
    {
        var log = _log!; // a message waits only once the log exists
        var releases = new List<Release>(due.Count);
        var read = new Dictionary<(Guid Partition, long Offset), LogRecord>(); // a batch read once serves every entry in it
        foreach (var entry in due)
        {
            var envelope = ReadEnvelope(log, entry, read);
            var release = new Release(entry, envelope);
            if (envelope is null)
                release.Failure = "The scheduled message is no longer in the delay log.";
            else
                await ResolveAsync(release);
            releases.Add(release);
        }

        // 0. A retry after a release failed part-way: a message whose intent is outstanding may be published already. The
        //    same marker search as startup recovery decides; an outstanding intent for the same target is kept as it is.
        var kept = new HashSet<Guid>();
        foreach (var release in releases)
        {
            if (!_outstanding.TryGetValue(release.Entry.Id, out var outstanding))
                continue;
            if (await FindMarkerAsync(outstanding, release.Entry, CancellationToken.None))
            {
                release.AlreadyPublished = true;
                release.Failure = null;
                Interlocked.Increment(ref _recoveredFromMarker);
                LogRecoveredFromMarker(_logger, release.Entry.Id);
            }

            if (release.MarkerLog is { } current && current.Id == outstanding.TargetTopicId)
                kept.Add(release.Entry.Id);
        }

        // 1. Intents: where each target ends now, so recovery knows where to look for the marker.
        var ends = new Dictionary<Guid, IReadOnlyList<PartitionEnd>>();
        var intents = new List<AppendRecord>();
        var written = new List<ReleaseIntent>();
        foreach (var release in releases)
        {
            if (release.MarkerLog is not { } target || release.AlreadyPublished || kept.Contains(release.Entry.Id))
                continue;
            if (!ends.TryGetValue(target.Id, out var targetEnds))
                ends[target.Id] = targetEnds = [.. target.Handles.Where(h => h.Log is not null).Select(h => new PartitionEnd(h.Id, h.Log!.LogEndOffset))];
            var intent = new ReleaseIntent(release.Entry.Id, target.Id, targetEnds);
            written.Add(intent);
            intents.Add(DelayFormat.Intent(intent));
        }

        if (intents.Count > 0)
        {
            await AppendAsync(log, intents);
            foreach (var intent in written)
                _outstanding[intent.ScheduleId] = intent;
            await _probe.ReachedAsync(ISchedulingProbe.ReleaseIntended);
        }

        // 2. Publish, with the release marker (not again where an earlier attempt's marker was found).
        foreach (var group in releases.Where(r => r.Failure is null && !r.AlreadyPublished && r.Topic is not null).GroupBy(r => r.Topic!))
            await PublishToTopicAsync(group.Key, [.. group]);
        foreach (var release in releases.Where(r => r.Failure is null && !r.AlreadyPublished && r.Exchange is not null))
        {
            await _probe.ReachedAsync(ISchedulingProbe.ReleaseExchangePublishing);
            await PublishToExchangeAsync(release);
        }

        await _probe.ReachedAsync(ISchedulingProbe.ReleasePublished);

        // 3. Tombstones: released (with the failure when the publish failed), and the intents done.
        var now = NowMs;
        var tombstones = new List<AppendRecord>(releases.Count * 2);
        var outcomes = new List<DelayOutcome>(releases.Count);
        foreach (var release in releases)
        {
            var outcome = Outcome(release.Entry, DelayRecordType.Released, Actor, now, release.Failure);
            outcomes.Add(outcome);
            tombstones.Add(DelayFormat.Outcome(outcome));
            if (release.MarkerLog is not null || _outstanding.ContainsKey(release.Entry.Id))
                tombstones.Add(DelayFormat.IntentDone(release.Entry.Id));
        }

        await AppendAsync(log, tombstones);
        foreach (var outcome in outcomes)
        {
            _outstanding.Remove(outcome.Id);
            _index.Remove(outcome.Id);
            _recent[outcome.Id] = outcome;
            Interlocked.Increment(ref _released);
            if (outcome.Failure is not null)
            {
                Interlocked.Increment(ref _failed);
                LogReleaseFailedFor(_logger, outcome.Id, outcome.Failure);
            }

            var id = outcome.Id;
            _ = _audit.WriteAsync(EndRow(outcome)).ContinueWith(
                t => { if (t.IsCompletedSuccessfully) _recent.TryRemove(id, out _); }, CancellationToken.None, TaskContinuationOptions.ExecuteSynchronously, TaskScheduler.Default);
        }
    }

    /// <summary>Finds the target as it is now: a topic, a queue (through the default exchange) or an exchange.</summary>
    private async Task ResolveAsync(Release release)
    {
        var entry = release.Entry;
        switch (entry.Kind)
        {
            case TargetKind.Topic:
                var topic = await TopicOfAsync(entry.TargetId, CancellationToken.None);
                if (topic is null)
                    release.Failure = $"Topic {entry.TargetId} no longer exists.";
                else
                    (release.Topic, release.MarkerLog) = (topic, topic);
                break;
            case TargetKind.Queue:
                if (_exchanges.FindQueue(entry.TargetId) is not { } queue)
                {
                    release.Failure = $"Queue {entry.TargetId} no longer exists.";
                    break;
                }

                var defaultExchange = await _exchanges.GetStateAsync(ExchangeNames.DefaultExchange, CancellationToken.None);
                release.Exchange = defaultExchange;
                release.RoutingKey = queue.Definition.Name;
                release.MarkerLog = await _exchanges.LogOfAsync(defaultExchange!, CancellationToken.None);
                break;
            case TargetKind.Exchange:
                if (await _exchanges.FindStateAsync(entry.TargetId, CancellationToken.None) is not { } exchange)
                {
                    release.Failure = $"Exchange {entry.TargetId} no longer exists.";
                    break;
                }

                release.Exchange = exchange;
                release.RoutingKey = release.Envelope!.RoutingKey ?? "";
                release.MarkerLog = await _exchanges.LogOfAsync(exchange, CancellationToken.None);
                break;
        }
    }

    private async Task PublishToTopicAsync(TopicLog topic, IReadOnlyList<Release> releases)
    {
        var records = releases.Select(r => Message(r, withMarker: true)).ToList();
        foreach (var byTtl in releases.Zip(records).GroupBy(p => p.First.Envelope!.TtlMs))
        {
            var result = await topic.PublishAsync([.. byTtl.Select(p => p.Second)], CancellationToken.None, expiry: new ExpiryStamp(byTtl.Key));
            if (result.IsFailure)
            {
                foreach (var (release, _) in byTtl)
                    release.Failure = $"Publishing to topic '{topic.Name}' failed: {result.Error.Message}";
            }
        }
    }

    private async Task PublishToExchangeAsync(Release release)
    {
        var envelope = release.Envelope!;
        var marker = new RecordHeader(DelayFormat.ReleasedFrom, DelayFormat.Marker(release.Entry.DelayPartitionId, release.Entry.DelayOffset));
        var command = new PublishToExchange(
            release.Exchange!.Name, release.RoutingKey, Message(release, withMarker: false),
            envelope.TtlMs is { } ttl ? TimeSpan.FromMilliseconds(ttl) : null, envelope.Lane);
        var result = await _exchanges.PublishCoreAsync(command, [marker], CancellationToken.None);
        if (result.IsFailure)
            release.Failure = $"Publishing to {(release.Entry.Kind == TargetKind.Queue ? "queue" : "exchange")} '{(release.Entry.Kind == TargetKind.Queue ? release.RoutingKey : release.Exchange.Name)}' failed ({result.Error.Code}): {result.Error.Message}";
    }

    /// <summary>The message as its producer gave it: its key, value, headers and timestamp (none: the release time).</summary>
    private static AppendRecord Message(Release release, bool withMarker)
    {
        var e = release.Envelope!;
        var headers = withMarker
            ? ReservedHeaders.With(e.Headers, new RecordHeader(DelayFormat.ReleasedFrom, DelayFormat.Marker(release.Entry.DelayPartitionId, release.Entry.DelayOffset)))
            : e.Headers;
        return new AppendRecord(e.Key, e.Value, e.Timestamp, headers);
    }

    // ---- Tests and benchmarks ----

    /// <summary>
    /// Waits until nothing is due now and no release is running: every message due at the current time is released (or
    /// failed). For tests and benchmarks, which move the clock and then wait for the release the timer started.
    /// </summary>
    public async Task WhenIdleAsync(CancellationToken cancellationToken = default)
    {
        await EnsureStartedAsync(cancellationToken);
        while (true)
        {
            var pass = Volatile.Read(ref _pass);
            bool due;
            await _gate.WaitAsync(cancellationToken);
            try
            {
                due = _index.EarliestDueMs is { } earliest && earliest <= NowMs;
            }
            finally
            {
                _gate.Release();
            }

            if (!due && !_releasing && Volatile.Read(ref _signalled) == 0)
                return;
            if (due)
                Wake();
            await pass.Task.WaitAsync(cancellationToken);
        }
    }

    /// <summary>Waits until every queued audit row is written.</summary>
    public Task FlushAuditAsync() => _audit.FlushAsync();

    // ---- Helpers ----

    private static TaskCompletionSource NewPass() => new(TaskCreationOptions.RunContinuationsAsynchronously);

    private async Task<TopicLog?> TopicOfAsync(Guid topicId, CancellationToken cancellationToken)
    {
        if (!_topicNames.TryGetValue(topicId, out var name))
        {
            await using var scope = _scopes.CreateAsyncScope();
            var db = scope.ServiceProvider.GetRequiredService<MessagingDbContext>();
            name = await db.Topics.AsNoTracking().Where(t => t.Id == topicId).Select(t => t.Name).SingleOrDefaultAsync(cancellationToken);
            if (name is null)
                return null;
            _topicNames[topicId] = name;
        }

        var topic = await _topics.GetTopicAsync(name, cancellationToken);
        return topic is not null && topic.Id == topicId ? topic : null;
    }

    /// <summary>
    /// Reads a waiting message from the delay log. Every record of each batch read is kept in <paramref name="read"/>, so
    /// the other due messages in the same batch are not read (and checked) again.
    /// </summary>
    private static ScheduledEnvelope? ReadEnvelope(TopicLog log, PendingSchedule entry, Dictionary<(Guid Partition, long Offset), LogRecord> read)
    {
        if (!read.TryGetValue((entry.DelayPartitionId, entry.DelayOffset), out var record))
        {
            if (log.Handle(entry.DelayPartitionId)?.Log is not { } partition)
                return null;
            var result = partition.Read(entry.DelayOffset);
            if (result.IsFailure)
                return null;
            foreach (var r in result.Value.Records)
                read[(entry.DelayPartitionId, r.Offset)] = r;
            if (!read.TryGetValue((entry.DelayPartitionId, entry.DelayOffset), out record))
                return null;
        }

        return DelayFormat.Classify(record).Type != DelayRecordType.Schedule ? null : DelayFormat.DecodeSchedule(record);
    }

    private static async Task AppendAsync(TopicLog log, IReadOnlyList<AppendRecord> records)
    {
        var result = await log.PublishAsync(records, CancellationToken.None);
        if (result.IsFailure)
            throw new InvalidOperationException($"Writing to the delay log failed: {result.Error.Message}");
    }

    private static IEnumerable<LogRecord> ReadAll(PartitionLog partition, long from)
    {
        var offset = Math.Max(from, partition.LogStartOffset);
        while (offset < partition.LogEndOffset)
        {
            var read = partition.Read(offset);
            if (read.IsFailure)
                yield break;
            foreach (var record in read.Value.Records)
            {
                if (record.Offset >= offset && !record.IsReserved)
                    yield return record;
            }

            if (read.Value.NextOffset <= offset)
                yield break;
            offset = read.Value.NextOffset;
        }
    }

    private static PendingSchedule Pending(ScheduledEnvelope e, Guid partitionId, long offset) =>
        new(e.Id, e.Kind, e.TargetId, e.DueMs, e.ScheduledAtMs, e.Actor, partitionId, offset, e.Key, e.TtlMs, e.Lane);

    private static DelayOutcome Outcome(PendingSchedule p, DelayRecordType type, string actor, long atMs, string? failure) =>
        new(p.Id, type, actor, atMs, failure, p.Kind, p.TargetId, p.DueMs, p.ScheduledBy, p.ScheduledAtMs, p.DelayPartitionId, p.DelayOffset);

    private static ScheduledRow ScheduledRowOf(PendingSchedule p) =>
        new(p.Id, p.ScheduledBy, p.ScheduledAtMs, p.Kind, p.TargetId, p.DueMs, p.DelayPartitionId, p.DelayOffset);

    private static ScheduleAuditRow EndRow(DelayOutcome o) => o.Type == DelayRecordType.Cancelled
        ? new CancelledRow(o.Id, o.Actor, o.AtMs)
        : new ReleasedRow(o.Id, o.Actor, o.AtMs, o.Failure);

    private static ScheduleInfo Info(PendingSchedule p) => new(
        p.Id, ScheduleState.Pending, p.Kind, p.TargetId, DateTimeOffset.FromUnixTimeMilliseconds(p.DueMs), DateTimeOffset.FromUnixTimeMilliseconds(p.ScheduledAtMs),
        p.ScheduledBy, p.Key, p.TtlMs is { } ttl ? TimeSpan.FromMilliseconds(ttl) : null, p.Lane, null, null, null);

    private static ScheduleInfo Info(DelayOutcome o) => new(
        o.Id, o.Type == DelayRecordType.Cancelled ? ScheduleState.Cancelled : ScheduleState.Released, o.Kind, o.TargetId,
        DateTimeOffset.FromUnixTimeMilliseconds(o.DueMs), DateTimeOffset.FromUnixTimeMilliseconds(o.ScheduledAtMs), o.ScheduledBy,
        null, null, null, o.Actor, DateTimeOffset.FromUnixTimeMilliseconds(o.AtMs), o.Failure);

    private static Result<ScheduleInfo, SchedulingError> Fail(SchedulingErrorCode code, string message) =>
        Result<ScheduleInfo, SchedulingError>.Failure(new SchedulingError(code, message));

    public async ValueTask DisposeAsync()
    {
        await _stop.CancelAsync();
        _timer.Dispose();
        if (_loop is not null)
            await _loop;
        _stop.Dispose();
    }

    [LoggerMessage(Level = LogLevel.Information, Message = "Created the delay log {Topic} with {Partitions} partitions.")]
    private static partial void LogCreated(ILogger logger, string topic, int partitions);

    [LoggerMessage(Level = LogLevel.Information, Message = "Rebuilt the delay index: {Pending} waiting, {Outcomes} ended, {Intents} release intents, in {Ms} ms.")]
    private static partial void LogRebuilt(ILogger logger, int pending, int outcomes, int intents, double ms);

    [LoggerMessage(Level = LogLevel.Information, Message = "Scheduled message {Id} was published before a crash (its marker is in the target): only its tombstone is written.")]
    private static partial void LogRecoveredFromMarker(ILogger logger, Guid id);

    [LoggerMessage(Level = LogLevel.Information, Message = "Wrote {Count} schedule audit rows a crash had lost.")]
    private static partial void LogReconciled(ILogger logger, int count);

    [LoggerMessage(Level = LogLevel.Information, Message = "Scheduled message {Id} was cancelled by {Actor}.")]
    private static partial void LogCancelled(ILogger logger, Guid id, string actor);

    [LoggerMessage(Level = LogLevel.Warning, Message = "The release of scheduled messages failed; it is tried again.")]
    private static partial void LogReleaseFailed(ILogger logger, Exception exception);

    [LoggerMessage(Level = LogLevel.Warning, Message = "Scheduled message {Id} could not be published when it was due: {Failure}")]
    private static partial void LogReleaseFailedFor(ILogger logger, Guid id, string failure);
}
