using System.Collections.Concurrent;
using Crossdock.Infrastructure.ChangeLog;
using Crossdock.Messaging.Broker;
using Crossdock.Messaging.Data;
using Crossdock.Messaging.Scheduling;
using Crossdock.Messaging.Storage;
using Crossdock.Messaging.Topics;
using Microsoft.Extensions.DependencyInjection;
using Microsoft.Extensions.Logging;

namespace Crossdock.Messaging.RequestReply;

/// <summary>
/// The broker-wide set of cancelled requests (MSG 8), by correlation id. A consumer group checks it where it checks a
/// message's TTL: a cancelled request that was not delivered yet is acked and skipped, never delivered. A responder holding
/// a delivered request sees it through <see cref="Watch"/>'s token. An entry is needed only until its request's deadline
/// (after that the request has expired anyway), so the set stays small: at the deadline the entry leaves memory and a
/// tombstone is appended to the cancel log. The set is persisted in <c>__rpc.cancels</c> (<see cref="CancelLogFormat"/>),
/// on disk before a cancel returns, and rebuilt from it at startup. Thread-safe.
/// </summary>
internal sealed partial class RequestCancellations : IDisposable
{
    public const string TopicName = TopicNames.ReservedPrefix + "rpc.cancels";

    /// <summary>The actor of the cancel log's creation and its tombstones.</summary>
    public const string Actor = "system";

    /// <summary>The cancel log: compacted by correlation id, every append on disk before it is acknowledged, no time or size retention.</summary>
    public static LogConfig Config { get; } = LogConfig.Default with
    {
        CleanupPolicy = CleanupPolicy.Compact,
        RetentionMs = long.MaxValue,
        RetentionBytes = null,
        FsyncPolicy = FsyncPolicy.BeforeAcknowledgement,
    };

    private readonly MessageBroker _topics;
    private readonly IServiceScopeFactory _scopes;
    private readonly TimeProvider _time;
    private readonly ILogger<RequestCancellations> _logger;
    private readonly ConcurrentDictionary<Guid, CancelEntry> _active = new();
    private readonly Dictionary<Guid, Watcher> _watched = [];
    private readonly Lock _lock = new();
    private readonly DueIndex<Guid> _deadlines = new();
    private readonly DueTimer _timer;
    private readonly SemaphoreSlim _start = new(1, 1);
    private readonly SemaphoreSlim _append = new(1, 1);
    private TopicLog? _log;
    private volatile bool _started;
    private long _tombstones;

    public RequestCancellations(MessageBroker topics, IServiceScopeFactory scopes, TimeProvider time, ILogger<RequestCancellations> logger)
    {
        _topics = topics;
        _scopes = scopes;
        _time = time;
        _logger = logger;
        _timer = new DueTimer(time, Sweep);
    }

    /// <summary>How many cancelled requests are in the set (their deadline has not passed).</summary>
    public int Count => _active.Count;

    /// <summary>How many tombstones the sweep has appended since startup.</summary>
    public long Tombstones => Interlocked.Read(ref _tombstones);

    /// <summary>The cancel log; null until the first cancel creates it.</summary>
    public TopicLog? Log => _log;

    /// <summary>True when the request was cancelled (and its deadline has not been swept yet).</summary>
    public bool IsCancelled(Guid correlationId) => _active.ContainsKey(correlationId);

    /// <summary>
    /// Opens the cancel log and rebuilds the set from it (runs once). Returns every entry the log still holds (expired ones
    /// included) so startup can write any CANCELLED audit row a crash lost; entries past their deadline get their tombstone.
    /// </summary>
    public async Task<IReadOnlyList<CancelEntry>> EnsureStartedAsync(CancellationToken cancellationToken = default)
    {
        if (_started)
            return [];
        await _start.WaitAsync(cancellationToken);
        try
        {
            if (_started)
                return [];
            _log = await _topics.GetTopicAsync(TopicName, cancellationToken);
            var entries = new Dictionary<Guid, CancelEntry>();
            if (_log is not null)
            {
                foreach (var info in _log.Layout.Partitions)
                {
                    if (_log.Handle(info.Id)?.Log is not { } partition)
                        continue;
                    foreach (var record in LogScan.ReadAll(partition))
                    {
                        var id = CancelLogFormat.KeyOf(record);
                        if (record.IsTombstone)
                            entries.Remove(id);
                        else
                            entries[id] = CancelLogFormat.Decode(record);
                    }
                }
            }

            var now = NowMs();
            lock (_lock)
            {
                foreach (var entry in entries.Values)
                {
                    _active[entry.CorrelationId] = entry;
                    _deadlines.Add(entry.CorrelationId, entry.DeadlineMs, entry.CorrelationId);
                }
            }

            _started = true;
            if (entries.Count > 0)
                LogRebuilt(_logger, entries.Count, entries.Values.Count(e => e.DeadlineMs <= now));
            long? earliest;
            lock (_lock)
                earliest = _deadlines.EarliestDueMs;
            if (earliest is { } at)
                _timer.ArmAt(at);
            return [.. entries.Values];
        }
        finally
        {
            _start.Release();
        }
    }

    /// <summary>
    /// Records a cancel: its record is appended to the cancel log (on disk before this returns), then the request joins the
    /// set and a responder watching it is told. Cancelling the same request again appends nothing.
    /// </summary>
    public async Task<bool> CancelAsync(CancelEntry entry, CancellationToken cancellationToken = default)
    {
        await EnsureStartedAsync(cancellationToken);
        if (_active.ContainsKey(entry.CorrelationId))
            return false;
        var log = await GetOrCreateLogAsync(cancellationToken);
        await AppendAsync(log, CancelLogFormat.Record(entry), cancellationToken);
        lock (_lock)
        {
            _active[entry.CorrelationId] = entry;
            _deadlines.Remove(entry.CorrelationId);
            _deadlines.Add(entry.CorrelationId, entry.DeadlineMs, entry.CorrelationId);
        }

        _timer.ArmAt(entry.DeadlineMs);
        CancellationTokenSource? watched;
        lock (_lock)
            watched = _watched.TryGetValue(entry.CorrelationId, out var watcher) ? watcher.Source : null;
        if (watched is not null)
            await watched.CancelAsync();
        return true;
    }

    /// <summary>
    /// A token that is cancelled when the request is (already cancelled when it is now). Every delivery of the same request
    /// that is open at once shares the token; each calls <see cref="Unwatch"/> once when its responder is done with it, and
    /// the token stays live until the last one has.
    /// </summary>
    public CancellationToken Watch(Guid correlationId)
    {
        Watcher watcher;
        bool cancelled;
        lock (_lock)
        {
            if (!_watched.TryGetValue(correlationId, out watcher!))
                _watched[correlationId] = watcher = new Watcher();
            watcher.Holders++;
            cancelled = _active.ContainsKey(correlationId);
        }

        // Outside the lock: cancelling runs the token's callbacks, which may watch or unwatch again.
        if (cancelled)
            watcher.Source.Cancel();
        return watcher.Source.Token;
    }

    /// <summary>
    /// One holder stops watching. The last one removes the entry (the source is not disposed: a holder may still read its
    /// token, and it has no timer to free).
    /// </summary>
    public void Unwatch(Guid correlationId)
    {
        lock (_lock)
        {
            if (_watched.TryGetValue(correlationId, out var watcher) && --watcher.Holders == 0)
                _watched.Remove(correlationId);
        }
    }

    /// <summary>How many requests a responder is watching right now.</summary>
    public int Watched
    {
        get
        {
            lock (_lock)
                return _watched.Count;
        }
    }

    /// <summary>The timer's callback: entries whose deadline has passed leave the set and get their tombstone.</summary>
    private void Sweep()
    {
        List<Guid> due = [];
        long? next;
        var now = NowMs();
        lock (_lock)
        {
            foreach (var (id, _, _) in _deadlines.Due(now))
            {
                _deadlines.Remove(id);
                _active.TryRemove(id, out _);
                due.Add(id);
            }

            next = _deadlines.EarliestDueMs;
        }

        if (next is { } at)
            _timer.ArmAt(at);
        if (due.Count == 0 || _log is not { } log)
            return;
        _ = Task.Run(async () =>
        {
            try
            {
                foreach (var chunk in due.Chunk(512))
                    await AppendAsync(log, [.. chunk.Select(id => CancelLogFormat.Tombstone(id, now))], CancellationToken.None);
                Interlocked.Add(ref _tombstones, due.Count);
            }
            catch (Exception e) when (e is IOException or InvalidOperationException or ObjectDisposedException or LogCorruptionException)
            {
                // The entries are past their deadline: a missing tombstone only keeps a dead entry in the log until the next startup sweeps it again.
                LogTombstoneFailed(_logger, e, due.Count);
            }
        });
    }

    private async Task AppendAsync(TopicLog log, AppendRecord record, CancellationToken cancellationToken) =>
        await AppendAsync(log, [record], cancellationToken);

    private async Task AppendAsync(TopicLog log, IReadOnlyList<AppendRecord> records, CancellationToken cancellationToken)
    {
        await _append.WaitAsync(cancellationToken);
        try
        {
            var appended = await log.PublishAsync(records, cancellationToken);
            if (appended.IsFailure)
                throw new InvalidOperationException($"Appending to {TopicName} failed: {appended.Error.Message}");
        }
        finally
        {
            _append.Release();
        }
    }

    private async Task<TopicLog> GetOrCreateLogAsync(CancellationToken cancellationToken)
    {
        if (_log is { } existing)
            return existing;
        await _start.WaitAsync(cancellationToken);
        try
        {
            if (_log is { } created)
                return created;
            if (await _topics.GetTopicAsync(TopicName, cancellationToken) is { } open)
                return _log = open;
            await using var scope = _scopes.CreateAsyncScope();
            scope.ServiceProvider.GetRequiredService<ActorContext>().Set(Actor);
            var staged = scope.ServiceProvider.GetRequiredService<TopicCommands>().Stage(new CreateTopic(TopicName, Config, 1, new PartitionBounds(1, 1)));
            if (staged.IsFailure)
                throw new InvalidOperationException($"Creating the cancel log failed: {staged.Error.Message}");
            await scope.ServiceProvider.GetRequiredService<MessagingDbContext>().SaveChangesAsync(cancellationToken);
            LogCreated(_logger, TopicName);
            return _log = await _topics.GetTopicAsync(TopicName, cancellationToken) ?? throw new InvalidOperationException("The cancel log was not created.");
        }
        finally
        {
            _start.Release();
        }
    }

    private long NowMs() => _time.GetUtcNow().ToUnixTimeMilliseconds();

    public void Dispose()
    {
        _timer.Dispose();
        lock (_lock)
            _watched.Clear();
    }

    [LoggerMessage(Level = LogLevel.Information, Message = "Created the cancel log {Topic}.")]
    private static partial void LogCreated(ILogger logger, string topic);

    [LoggerMessage(Level = LogLevel.Information, Message = "Rebuilt the cancel set from the cancel log: {Count} cancelled requests ({Expired} already past their deadline).")]
    private static partial void LogRebuilt(ILogger logger, int count, int expired);

    [LoggerMessage(Level = LogLevel.Warning, Message = "Appending {Count} cancel-log tombstones failed; the next startup sweeps them again.")]
    private static partial void LogTombstoneFailed(ILogger logger, Exception exception, int count);

    /// <summary>The token source of a watched request and how many open deliveries hold it.</summary>
    private sealed class Watcher
    {
        public CancellationTokenSource Source { get; } = new();

        public int Holders { get; set; }
    }
}
