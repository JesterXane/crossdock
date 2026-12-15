using System.Collections.Concurrent;
using Crossdock.Kernel;
using Crossdock.Infrastructure.ChangeLog;
using Crossdock.Messaging.Broker;
using Crossdock.Messaging.Exchanges;
using Crossdock.Messaging.Groups.DeadLetters;
using Crossdock.Messaging.Groups.Offsets;
using Crossdock.Messaging.Groups.Replay;
using Crossdock.Messaging.Groups.Retries;
using Crossdock.Messaging.Groups.Shadows;
using Crossdock.Messaging.Storage;
using Microsoft.Extensions.DependencyInjection;
using Microsoft.Extensions.Hosting;
using Microsoft.Extensions.Logging;

namespace Crossdock.Messaging.Groups;

/// <summary>
/// The group coordinator of this process: the running groups (<see cref="GroupRuntime"/>), members joining them, the
/// consumer lag of every group, and consumed retention for queues. Internal to the module; no Contracts type and no HTTP.
/// </summary>
internal sealed partial class GroupCoordinator(
    MessageBroker topics, ExchangeBroker exchanges, OffsetsStore offsets, IServiceScopeFactory scopes, Crossdock.Resilience.IJitterSource jitter, DeadLetterQueues deadLetters,
    DeadLetterAuditSink audit, TimeProvider time, RequestReply.RequestReplyBroker requests, ILoggerFactory loggers, ILogger<GroupCoordinator> logger)
{
    private readonly GroupServices _services = new(offsets, exchanges, jitter, deadLetters, audit, time, topics, requests);

    private readonly ConcurrentDictionary<Guid, GroupRuntime> _groups = new();
    private readonly ConcurrentDictionary<Guid, IReadOnlyList<Guid>> _readers = new();
    private readonly SemaphoreSlim _starting = new(1, 1);
    private readonly SemaphoreSlim _reconciling = new(1, 1);
    private readonly ConcurrentDictionary<Guid, TaskCompletionSource> _promotions = new();
    private volatile bool _reconciled;

    public OffsetsStore Offsets => offsets;

    /// <summary>The groups running in this process.</summary>
    public IReadOnlyCollection<GroupRuntime> Running => (IReadOnlyCollection<GroupRuntime>)_groups.Values;

    public GroupRuntime? Find(Guid groupId) => _groups.GetValueOrDefault(groupId);

    /// <summary>
    /// Joins the group as a new member. With an instance id the member is static: if a live member has that id, the new one
    /// takes over its partitions with no rebalance (a restart within the session timeout).
    /// </summary>
    public async Task<Result<GroupMember, ConsumerError>> JoinAsync(string group, string? instanceId = null, CancellationToken cancellationToken = default)
    {
        if (instanceId is not null && !GroupNames.IsValid(instanceId))
            return Result<GroupMember, ConsumerError>.Failure(new ConsumerError(ConsumerErrorCode.InvalidInstanceId, $"'{instanceId}' is not a valid instance id."));

        var runtime = await StartAsync(group, cancellationToken);
        if (runtime is null)
            return Result<GroupMember, ConsumerError>.Failure(new ConsumerError(ConsumerErrorCode.GroupNotFound, $"No group is named '{group}'."));

        if (instanceId is not null)
        {
            await using var scope = scopes.CreateAsyncScope();
            scope.ServiceProvider.GetRequiredService<ActorContext>().Set(OffsetsStore.Actor);
            await scope.ServiceProvider.GetRequiredService<GroupCommands>().RegisterStaticMemberAsync(runtime.Id, instanceId, cancellationToken);
        }

        return Result<GroupMember, ConsumerError>.Success(new GroupMember(runtime, runtime.Join(instanceId), instanceId));
    }

    /// <summary>The running group with that name, started (from its saved state) if it is not running; null when there is none.</summary>
    public Task<GroupRuntime?> StartAsync(string name, CancellationToken cancellationToken = default) =>
        StartAsync(_groups.Values.FirstOrDefault(g => g.Name == name), registry => registry.FindAsync(name, cancellationToken), cancellationToken);

    /// <summary>The running group with that id, started if it is not running; null when there is none.</summary>
    public Task<GroupRuntime?> StartAsync(Guid id, CancellationToken cancellationToken = default) =>
        StartAsync(_groups.GetValueOrDefault(id), registry => registry.FindAsync(id, cancellationToken), cancellationToken);

    private async Task<GroupRuntime?> StartAsync(GroupRuntime? running, Func<GroupRegistry, Task<GroupDefinition?>> find, CancellationToken cancellationToken)
    {
        if (running is { IsClosed: false })
            return running;
        await EnsureReconciledAsync(cancellationToken);

        GroupRuntime runtime;
        while (true)
        {
            TaskCompletionSource? promotion = null;
            await _starting.WaitAsync(cancellationToken);
            try
            {
                await offsets.EnsureLoadedAsync(cancellationToken);
                await using var scope = scopes.CreateAsyncScope();
                var definition = await find(scope.ServiceProvider.GetRequiredService<GroupRegistry>());
                if (definition is null)
                    return null;
                if (!_promotions.TryGetValue(definition.Id, out promotion))
                {
                        if (_groups.TryGetValue(definition.Id, out var raced) && !raced.IsClosed)
                        return raced;
                    runtime = new GroupRuntime(
                        definition.Id, definition.Name, definition.Settings, await OpenTopicsAsync(definition, cancellationToken), _services,
                        loggers.CreateLogger($"{typeof(GroupRuntime).FullName}.{definition.Name}"));
                    foreach (var dlq in await deadLetters.OfGroupAsync(definition.Id, cancellationToken))
                        runtime.AttachDlq(dlq);
                    await RefreshShadowStateAsync(runtime, scope.ServiceProvider.GetRequiredService<Data.MessagingDbContext>(), cancellationToken);
                    runtime.Initialize();
                    _groups[definition.Id] = runtime;
                    break;
                }
            }
            finally
            {
                _starting.Release();
            }

            // Being promoted (MSG 6): wait for the switch, then look the group up again.
            await promotion.Task.WaitAsync(cancellationToken);
        }

        if (runtime.HasPendingDeadLetters)
            await runtime.PumpDeadLettersAsync(cancellationToken); // a crash left letters half written: finish them
        return runtime;
    }

    /// <summary>
    /// Starts every group that a crash left with a dead letter half written, so it is finished at once; first finishes the
    /// rewinds and promotions a crash left half done (MSG 6).
    /// </summary>
    public async Task StartPendingAsync(CancellationToken cancellationToken = default)
    {
        await EnsureReconciledAsync(cancellationToken);
        foreach (var groupId in offsets.GroupsWithPendingDeadLetters())
            await StartAsync(groupId, cancellationToken);
    }

    /// <summary>How many held messages of parked keys the group's partition has (they count as lag but not as lag growth).</summary>
    public int HeldIn(Guid groupId, Guid partitionId) => _groups.TryGetValue(groupId, out var runtime) ? runtime.Held(partitionId) : 0;

    private async Task<IReadOnlyList<SubscribedTopic>> OpenTopicsAsync(GroupDefinition definition, CancellationToken cancellationToken)
    {
        if (definition.Subscriptions.Any(s => s.Queue is not null))
            await exchanges.EnsureInitializedAsync(cancellationToken);
        var opened = new List<SubscribedTopic>();
        foreach (var subscription in definition.Subscriptions)
        {
            if (await topics.GetTopicAsync(subscription.TopicName, cancellationToken) is { } topic)
                opened.Add(new SubscribedTopic(topic, subscription.Queue, subscription.Retry));
        }

        _readers.Clear(); // the topic-to-groups map is rebuilt on the next tick
        return opened;
    }

    /// <summary>
    /// MSG 6: writes a new subscription's one-time start position as the group's first snapshot in every partition of the
    /// topic that has data (sealed ones included), in one record batch, before the group starts reading the topic. Earliest
    /// is each log start, latest each end, a time the first offset stamped at or after it. Returns the positions written.
    /// </summary>
    public async Task<IReadOnlyList<RewindTarget>> WriteStartPositionAsync(Guid groupId, string topicName, Replay.RewindTo start, CancellationToken cancellationToken = default)
    {
        var topic = await topics.GetTopicAsync(topicName, cancellationToken) ?? throw new InvalidOperationException($"Topic '{topicName}' is not open.");
        return await WriteStartPositionAsync(groupId, topic, start, cancellationToken);
    }

    /// <inheritdoc cref="WriteStartPositionAsync(Guid, string, Replay.RewindTo, CancellationToken)"/>
    public async Task<IReadOnlyList<RewindTarget>> WriteStartPositionAsync(Guid groupId, TopicLog topic, Replay.RewindTo start, CancellationToken cancellationToken = default)
    {
        if (start is Replay.RewindTo.Offsets)
            throw new ArgumentException("A start position is earliest, latest or a time.", nameof(start));
        var targets = Replay.RewindPositions.Resolve(topic, start);
        if (targets.IsFailure)
            throw new InvalidOperationException(targets.Error.Message);
        await offsets.EnsureLoadedAsync(cancellationToken);
        var now = time.GetUtcNow().ToUnixTimeMilliseconds();
        var writes = targets.Value
            .Select(t => new OffsetKey(groupId, t.PartitionId))
            .Zip(targets.Value, (key, t) => new OffsetWrite(key, new OffsetSnapshot(t.Offset, now, []), offsets.VersionOf(key) + 1))
            .ToList();
        if (writes.Count > 0)
            await offsets.WriteAtomicallyAsync(writes, cancellationToken);
        return targets.Value;
    }

    /// <summary>
    /// Called by the group commands after a subscription, settings or shadow change: a running group picks it up at once.
    /// </summary>
    public async Task GroupChangedAsync(Guid groupId, CancellationToken cancellationToken = default)
    {
        _readers.Clear();
        if (!_groups.TryGetValue(groupId, out var runtime))
            return;
        await using var scope = scopes.CreateAsyncScope();
        var definition = await scope.ServiceProvider.GetRequiredService<GroupRegistry>().FindAsync(groupId, cancellationToken);
        if (definition is null)
            return;
        runtime.UpdateSettings(definition.Settings);
        runtime.UpdateSubscriptions(await OpenTopicsAsync(definition, cancellationToken));
        await RefreshShadowStateAsync(runtime, scope.ServiceProvider.GetRequiredService<Data.MessagingDbContext>(), cancellationToken);
    }

    // ---- Replay and shadows (MSG 6) ----

    /// <summary>Sets the group's shadow flag and result sink from the tables.</summary>
    private async Task RefreshShadowStateAsync(GroupRuntime runtime, Data.MessagingDbContext db, CancellationToken cancellationToken)
    {
        var isShadow = await Microsoft.EntityFrameworkCore.EntityFrameworkQueryableExtensions.AnyAsync(
            db.ShadowGroups, s => s.ShadowGroupId == runtime.Id, cancellationToken);
        var sink = await ResultSinks.NameOfAsync(db, runtime.Id, cancellationToken);
        runtime.SetShadowState(isShadow, sink is null ? null : await topics.GetTopicAsync(sink, cancellationToken));
    }

    /// <summary>
    /// Marks a promotion in progress: starting either group waits until it is done. Disposing it stops both running groups
    /// (closed by the promotion), so the next join starts the promoted group from its new definition and offsets, or, when
    /// the promotion failed before its switch, the live group from its own.
    /// </summary>
    public IDisposable BeginPromotion(Guid liveGroupId, Guid shadowGroupId)
    {
        var done = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        _promotions[liveGroupId] = done;
        _promotions[shadowGroupId] = done;
        return new Promotion(this, liveGroupId, shadowGroupId, done);
    }

    private sealed class Promotion(GroupCoordinator coordinator, Guid live, Guid shadow, TaskCompletionSource done) : IDisposable
    {
        public void Dispose()
        {
            coordinator._groups.TryRemove(live, out _);
            coordinator._groups.TryRemove(shadow, out _);
            coordinator._readers.Clear();
            coordinator._promotions.TryRemove(live, out _);
            coordinator._promotions.TryRemove(shadow, out _);
            done.TrySetResult();
        }
    }

    /// <summary>
    /// Once per process, before any group starts: finishes what a crash left half done. A rewind's marker means the rewind
    /// happened: its audit is written (once), then the marker tombstoned. A promotion's marker means the switch happened: its
    /// database step is run (once), then the marker tombstoned.
    /// </summary>
    public async Task EnsureReconciledAsync(CancellationToken cancellationToken = default)
    {
        if (_reconciled)
            return;
        await _reconciling.WaitAsync(cancellationToken);
        try
        {
            if (_reconciled)
                return;
            await offsets.EnsureLoadedAsync(cancellationToken);
            foreach (var (key, value) in offsets.Markers(OffsetRecord.RewindPendingType))
            {
                var marker = ReplayMarkers.DecodeRewind(key, value);
                await using (var scope = scopes.CreateAsyncScope())
                {
                    scope.ServiceProvider.GetRequiredService<ActorContext>().Set(DeadLetterQueues.Actor);
                    await scope.ServiceProvider.GetRequiredService<GroupActionAudit>().RewoundAsync(marker, cancellationToken);
                }

                await offsets.WriteAtomicallyAsync([OffsetWrite.ForMarker(key, null, offsets.VersionOf(key) + 1)], cancellationToken);
                LogReconciled(logger, "rewind", marker.ActionId);
            }

            foreach (var (key, value) in offsets.Markers(OffsetRecord.PromotionType))
            {
                var marker = ReplayMarkers.DecodePromotion(key, value);
                await using (var scope = scopes.CreateAsyncScope())
                {
                    scope.ServiceProvider.GetRequiredService<ActorContext>().Set(DeadLetterQueues.Actor);
                    await scope.ServiceProvider.GetRequiredService<PromotionStep>().CommitAsync(marker, cancellationToken);
                }

                await offsets.WriteAtomicallyAsync([OffsetWrite.ForMarker(key, null, offsets.VersionOf(key) + 1)], cancellationToken);
                LogReconciled(logger, "promotion", marker.ActionId);
            }

            _reconciled = true;
        }
        finally
        {
            _reconciling.Release();
        }
    }

    public bool HasLiveMembers(Guid groupId) => _groups.TryGetValue(groupId, out var runtime) && runtime.HasMembers;

    /// <summary>After a group's rows are deleted: stops it and writes a tombstone for each of its offsets records.</summary>
    public async Task ForgetAsync(Guid groupId, CancellationToken cancellationToken = default)
    {
        _groups.TryRemove(groupId, out _);
        _readers.Clear();
        await offsets.EnsureLoadedAsync(cancellationToken);
        foreach (var key in offsets.KeysOf(groupId))
            await offsets.WriteAsync(key, null, long.MaxValue, cancellationToken);
    }

    /// <summary>
    /// One maintenance pass: every running group declares silent members dead, expires leases (failed attempts, saved now),
    /// follows splits, merges and parks, and writes its pending dead letters;
    /// retired partitions a group has finished get their offsets tombstone; the topic-to-groups map is refreshed.
    /// </summary>
    public async Task TickAsync(CancellationToken cancellationToken = default)
    {
        foreach (var runtime in _groups.Values)
        {
            runtime.Tick();
            await runtime.WriteInOrderAsync(runtime.DirtyWrites(), cancellationToken); // failed attempts and carried-over parks
            if (runtime.HasPendingDeadLetters)
                await runtime.PumpDeadLettersAsync(cancellationToken);
            foreach (var partitionId in runtime.RetiredAndFinished())
                await offsets.WriteAsync(new OffsetKey(runtime.Id, partitionId), null, long.MaxValue, cancellationToken);
        }

        await RefreshReadersAsync(cancellationToken);
    }

    // ---- Lag ----

    /// <summary>The groups that read the topic, as of the last refresh (every tick, and after any group change).</summary>
    public IReadOnlyList<Guid> GroupsReading(Guid topicId) => _readers.GetValueOrDefault(topicId) ?? [];

    /// <summary>Reloads, for every open topic, the groups that read it (an index search per topic).</summary>
    public async Task RefreshReadersAsync(CancellationToken cancellationToken = default)
    {
        await using var scope = scopes.CreateAsyncScope();
        var registry = scope.ServiceProvider.GetRequiredService<GroupRegistry>();
        foreach (var topic in topics.OpenTopics)
        {
            if (topic.IsClosed)
                continue;
            _readers[topic.Id] = await registry.GroupsReadingAsync(topic.Id, cancellationToken);
        }
    }

    /// <summary>
    /// The lag of a group in a partition: messages not acked yet, as of the last appended snapshot. Log end (or seal end)
    /// minus the committed offset minus the acked messages above it; a group with no snapshot starts at the oldest offset.
    /// </summary>
    public long Lag(Guid groupId, PartitionHandle partition)
    {
        var log = partition.Log;
        if (log is null)
            return 0;
        try
        {
            var end = partition.Info.Seal?.EndOffset ?? log.LogEndOffset;
            var snapshot = offsets.Get(new OffsetKey(groupId, partition.Id));
            var committed = Math.Max(snapshot?.Committed ?? 0, log.LogStartOffset);
            var ackedAbove = snapshot?.Acked.Where(r => r.End > committed).Sum(r => r.End - Math.Max(r.Start, committed)) ?? 0;
            return Math.Max(0, end - committed - ackedAbove);
        }
        catch (ObjectDisposedException)
        {
            return 0;
        }
    }

    // ---- Consumed retention for queues ----

    /// <summary>
    /// Consumed retention: in every queue that groups read, deletes the closed segments wholly below the lowest committed
    /// offset of every group reading it. The pointers go with them, so the exchange logs' retention hold (run next) releases
    /// what they held; no pointer is left pointing at deleted data. Queues no group reads are not touched. Returns the number
    /// of segments deleted.
    /// </summary>
    public async Task<int> ApplyConsumedRetentionAsync(CancellationToken cancellationToken = default)
    {
        if (!exchanges.IsInitialized || exchanges.Queues.Count == 0)
            return 0;
        await offsets.EnsureLoadedAsync(cancellationToken);
        await using var scope = scopes.CreateAsyncScope();
        var registry = scope.ServiceProvider.GetRequiredService<GroupRegistry>();
        var deleted = 0;
        foreach (var queue in exchanges.Queues)
        {
            if (queue.Topic.IsClosed)
                continue;
            var groups = await registry.GroupsReadingAsync(queue.Topic.Id, cancellationToken);
            if (groups.Count == 0)
                continue;
            foreach (var handle in queue.Topic.Handles)
            {
                if (handle.Log is not { } log)
                    continue;
                var consumed = groups.Min(g => offsets.Get(new OffsetKey(g, handle.Id))?.Committed ?? 0);
                try
                {
                    if (consumed <= log.LogStartOffset)
                        continue;
                    var segments = log.ApplyHold(consumed);
                    if (segments > 0)
                    {
                        deleted += segments;
                        LogConsumed(logger, queue.Definition.Name, handle.Id, segments, consumed, groups.Count);
                    }
                }
                catch (ObjectDisposedException)
                {
                    // retired or deleted meanwhile
                }
            }
        }

        return deleted;
    }

    [LoggerMessage(Level = LogLevel.Information, Message = "Finished the {Operation} {ActionId} that a crash left half done.")]
    private static partial void LogReconciled(ILogger logger, string operation, Guid actionId);

    [LoggerMessage(Level = LogLevel.Information, Message =
        "Consumed retention: deleted {Segments} segments of queue {Queue} partition {PartitionId}, below offset {Consumed} that all {Groups} groups reading it have committed.")]
    private static partial void LogConsumed(ILogger logger, string queue, Guid partitionId, int segments, long consumed, int groups);
}

/// <summary>Loads the consumer offsets at startup, then runs the group coordinator's maintenance once a second (by the app's clock).</summary>
internal sealed partial class GroupCoordinatorService(GroupCoordinator coordinator, TimeProvider time, ILogger<GroupCoordinatorService> logger) : BackgroundService
{
    public static readonly TimeSpan Interval = TimeSpan.FromSeconds(1);

    protected override async Task ExecuteAsync(CancellationToken stoppingToken)
    {
        try
        {
            await coordinator.Offsets.EnsureLoadedAsync(stoppingToken);
            await coordinator.StartPendingAsync(stoppingToken);
            using var timer = new PeriodicTimer(Interval, time);
            while (await timer.WaitForNextTickAsync(stoppingToken))
            {
                try
                {
                    await coordinator.TickAsync(stoppingToken);
                }
                catch (Exception e) when (e is not OperationCanceledException)
                {
                    LogFailed(logger, e);
                }
            }
        }
        catch (OperationCanceledException)
        {
            // stopping
        }
    }

    [LoggerMessage(Level = LogLevel.Error, Message = "A group coordinator pass failed; the next one runs on the next tick.")]
    private static partial void LogFailed(ILogger logger, Exception exception);
}
