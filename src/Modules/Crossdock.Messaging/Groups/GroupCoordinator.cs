using System.Collections.Concurrent;
using Crossdock.Contracts;
using Crossdock.Infrastructure.ChangeLog;
using Crossdock.Messaging.Broker;
using Crossdock.Messaging.Exchanges;
using Crossdock.Messaging.Groups.Offsets;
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
    MessageBroker topics, ExchangeBroker exchanges, OffsetsStore offsets, IServiceScopeFactory scopes, TimeProvider time,
    ILoggerFactory loggers, ILogger<GroupCoordinator> logger)
{
    private readonly ConcurrentDictionary<Guid, GroupRuntime> _groups = new();
    private readonly ConcurrentDictionary<Guid, IReadOnlyList<Guid>> _readers = new();
    private readonly SemaphoreSlim _starting = new(1, 1);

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

        var runtime = await RuntimeAsync(group, cancellationToken);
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

    private async Task<GroupRuntime?> RuntimeAsync(string name, CancellationToken cancellationToken)
    {
        var running = _groups.Values.FirstOrDefault(g => g.Name == name);
        if (running is not null)
            return running;

        await _starting.WaitAsync(cancellationToken);
        try
        {
            running = _groups.Values.FirstOrDefault(g => g.Name == name);
            if (running is not null)
                return running;
            await offsets.EnsureLoadedAsync(cancellationToken);
            await using var scope = scopes.CreateAsyncScope();
            var definition = await scope.ServiceProvider.GetRequiredService<GroupRegistry>().FindAsync(name, cancellationToken);
            if (definition is null)
                return null;
            var runtime = new GroupRuntime(
                definition.Id, definition.Name, definition.Settings, await OpenTopicsAsync(definition, cancellationToken), offsets, exchanges, time,
                loggers.CreateLogger($"{typeof(GroupRuntime).FullName}.{definition.Name}"));
            _groups[definition.Id] = runtime;
            return runtime;
        }
        finally
        {
            _starting.Release();
        }
    }

    private async Task<IReadOnlyList<SubscribedTopic>> OpenTopicsAsync(GroupDefinition definition, CancellationToken cancellationToken)
    {
        if (definition.Subscriptions.Any(s => s.Queue is not null))
            await exchanges.EnsureInitializedAsync(cancellationToken);
        var opened = new List<SubscribedTopic>();
        foreach (var subscription in definition.Subscriptions)
        {
            if (await topics.GetTopicAsync(subscription.TopicName, cancellationToken) is { } topic)
                opened.Add(new SubscribedTopic(topic, subscription.Queue));
        }

        _readers.Clear(); // the topic-to-groups map is rebuilt on the next tick
        return opened;
    }

    /// <summary>Called by the group commands after a subscription or settings change: a running group picks it up at once.</summary>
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
    /// One maintenance pass: every running group declares silent members dead, expires leases and follows splits and merges;
    /// retired partitions a group has finished get their offsets tombstone; the topic-to-groups map is refreshed.
    /// </summary>
    public async Task TickAsync(CancellationToken cancellationToken = default)
    {
        foreach (var runtime in _groups.Values)
        {
            runtime.Tick();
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
