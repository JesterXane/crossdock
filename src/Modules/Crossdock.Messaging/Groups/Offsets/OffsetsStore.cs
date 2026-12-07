using System.Collections.Concurrent;
using Crossdock.Infrastructure.ChangeLog;
using Crossdock.Messaging.Broker;
using Crossdock.Messaging.Storage;
using Crossdock.Messaging.Topics;
using Microsoft.Extensions.DependencyInjection;
using Microsoft.Extensions.Logging;

namespace Crossdock.Messaging.Groups.Offsets;

/// <summary>
/// The committed offsets and acks of every group, kept in the internal compacted topic <c>__consumer_offsets</c> (see
/// <see cref="OffsetRecord"/>) and in memory, with the retries, parked keys and redrive state of MSG 5. The topic is created the first time a group writes; at startup every record is
/// read back and the latest one per key wins.
/// </summary>
/// <remarks>
/// <b>Group commit.</b> Writers hand over a snapshot with a version (increasing per key) and wait. One writer at a time
/// appends every pending snapshot (the newest per key) in one publish and wakes all the writers it covered, so acks from
/// many consumers share an append. A write returns only after its snapshot, or a newer one of the same key, is appended:
/// an ack that returned is never redelivered, even after a crash.
/// </remarks>
internal sealed partial class OffsetsStore(MessageBroker broker, IServiceScopeFactory scopes, TimeProvider time, ILogger<OffsetsStore> logger)
{
    /// <summary>The internal topic's name (Kafka's), with the reserved prefix.</summary>
    public const string TopicName = TopicNames.ReservedPrefix + "consumer_offsets";

    /// <summary>The actor recorded in the change log when the topic is created.</summary>
    public const string Actor = "system:messaging-groups";

    /// <summary>Compacted, 100 MiB segments (Kafka's offsets.topic.segment.bytes), other settings at their defaults.</summary>
    public static LogConfig Config { get; } = LogConfig.Default with { CleanupPolicy = CleanupPolicy.Compact, SegmentBytes = 100 * 1024 * 1024 };

    private readonly ConcurrentDictionary<OffsetKey, OffsetSnapshot> _latest = new();
    private readonly SemaphoreSlim _loading = new(1, 1);
    private readonly SemaphoreSlim _flush = new(1, 1);
    private readonly Lock _pendingLock = new();
    private readonly Dictionary<OffsetKey, long> _writtenVersions = [];
    private Dictionary<OffsetKey, Pending> _pending = [];
    private volatile TopicLog? _topic;
    private volatile bool _loaded;
    private long _appends;
    private long _snapshotsWritten;

    /// <summary>How many appends the store has made (each holds one or more snapshots).</summary>
    public long Appends => Interlocked.Read(ref _appends);

    /// <summary>How many snapshots (records) the store has written.</summary>
    public long SnapshotsWritten => Interlocked.Read(ref _snapshotsWritten);

    public bool IsLoaded => _loaded;

    /// <summary>The latest snapshot of a group in a partition; null when the group has none there (it starts at the oldest offset).</summary>
    public OffsetSnapshot? Get(OffsetKey key) => _latest.GetValueOrDefault(key);

    /// <summary>Every key of a group that has a snapshot (source partitions and dead-letter queue partitions).</summary>
    public IReadOnlyList<OffsetKey> KeysOf(Guid groupId) => [.. _latest.Keys.Where(k => k.GroupId == groupId)];

    /// <summary>The groups with a dead letter whose append is not confirmed yet (a crash between deciding and appending).</summary>
    public IReadOnlyList<Guid> GroupsWithPendingDeadLetters() =>
        [.. _latest.Where(kv => kv.Value.HasPendingDeadLetters).Select(kv => kv.Key.GroupId).Distinct()];

    /// <summary>Reads every record of the topic once (when it exists). Every other call waits for it.</summary>
    public async Task EnsureLoadedAsync(CancellationToken cancellationToken = default)
    {
        if (_loaded)
            return;
        await _loading.WaitAsync(cancellationToken);
        try
        {
            if (_loaded)
                return;
            var topic = await broker.GetTopicAsync(TopicName, cancellationToken);
            var records = 0;
            if (topic is not null)
            {
                _topic = topic;
                var reader = new TopicReader(topic, HashRange.Full);
                while (reader.Poll() is { Count: > 0 } batch)
                {
                    foreach (var record in batch)
                    {
                        records++;
                        if (record.Record.Key is not { } keyBytes)
                            continue;
                        var key = OffsetRecord.DecodeKey(keyBytes);
                        if (record.Record.Value is { } value)
                            _latest[key] = OffsetRecord.DecodeValue(value, key.Type);
                        else
                            _latest.TryRemove(key, out _);
                    }
                }
            }

            _loaded = true;
            LogLoaded(logger, records, _latest.Count);
        }
        finally
        {
            _loading.Release();
        }
    }

    /// <summary>Writes a snapshot (null: a tombstone) of version <paramref name="version"/>; returns once it or a newer one is appended.</summary>
    public async Task WriteAsync(OffsetKey key, OffsetSnapshot? snapshot, long version, CancellationToken cancellationToken = default)
    {
        await EnsureLoadedAsync(cancellationToken);
        var done = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        lock (_pendingLock)
        {
            if (_writtenVersions.TryGetValue(key, out var written) && written >= version)
                return; // a newer snapshot, taken after this one, is already appended
            if (_pending.TryGetValue(key, out var pending))
            {
                if (version > pending.Version)
                    _pending[key] = pending = pending with { Snapshot = snapshot, Version = version };
                pending.Waiters.Add(done);
            }
            else
            {
                _pending[key] = new Pending(snapshot, version, [done]);
            }
        }

        await _flush.WaitAsync(CancellationToken.None);
        try
        {
            if (!done.Task.IsCompleted)
                await FlushAsync();
        }
        finally
        {
            _flush.Release();
        }

        await done.Task;
    }

    /// <summary>Appends every pending snapshot in one publish. Called by one writer at a time.</summary>
    private async Task FlushAsync()
    {
        Dictionary<OffsetKey, Pending> batch;
        lock (_pendingLock)
        {
            batch = _pending;
            _pending = [];
        }

        if (batch.Count == 0)
            return;
        try
        {
            var topic = await TopicAsync();
            var now = time.GetUtcNow().ToUnixTimeMilliseconds();
            var records = batch.Select(kv => new AppendRecord(
                OffsetRecord.EncodeKey(kv.Key), kv.Value.Snapshot is { } s ? OffsetRecord.EncodeValue(s, kv.Key.Type) : null, now)).ToList();
            var result = await topic.PublishAsync(records, CancellationToken.None);
            if (result.IsFailure)
                throw new InvalidOperationException($"Writing {records.Count} offsets records to {TopicName} failed: {result.Error.Message}");

            Interlocked.Increment(ref _appends);
            Interlocked.Add(ref _snapshotsWritten, records.Count);
            lock (_pendingLock)
            {
                foreach (var (key, pending) in batch)
                {
                    _writtenVersions[key] = pending.Version;
                    if (pending.Snapshot is { } snapshot)
                        _latest[key] = snapshot;
                    else
                        _latest.TryRemove(key, out _);
                }
            }

            foreach (var pending in batch.Values)
            {
                foreach (var waiter in pending.Waiters)
                    waiter.TrySetResult();
            }
        }
        catch (Exception e)
        {
            foreach (var pending in batch.Values)
            {
                foreach (var waiter in pending.Waiters)
                    waiter.TrySetException(e);
            }
        }
    }

    /// <summary>The open topic, created the first time it is needed.</summary>
    private async Task<TopicLog> TopicAsync()
    {
        if (_topic is { IsClosed: false } open)
            return open;
        if (await broker.GetTopicAsync(TopicName) is { } existing)
            return _topic = existing;

        await using var scope = scopes.CreateAsyncScope();
        scope.ServiceProvider.GetRequiredService<ActorContext>().Set(Actor);
        var staged = scope.ServiceProvider.GetRequiredService<TopicCommands>().Stage(new CreateTopic(TopicName, Config));
        if (staged.IsFailure)
            throw new InvalidOperationException(staged.Error.Message);
        await scope.ServiceProvider.GetRequiredService<Data.MessagingDbContext>().SaveChangesAsync();
        LogCreated(logger, TopicName);
        return _topic = await broker.GetTopicAsync(TopicName) ?? throw new InvalidOperationException($"Topic {TopicName} was not created.");
    }

    private sealed record Pending(OffsetSnapshot? Snapshot, long Version, List<TaskCompletionSource> Waiters);

    [LoggerMessage(Level = LogLevel.Information, Message = "Loaded the consumer offsets: {Records} records read, {Keys} group partitions with progress.")]
    private static partial void LogLoaded(ILogger logger, int records, int keys);

    [LoggerMessage(Level = LogLevel.Information, Message = "Created the internal topic {Topic} (compacted).")]
    private static partial void LogCreated(ILogger logger, string topic);
}
