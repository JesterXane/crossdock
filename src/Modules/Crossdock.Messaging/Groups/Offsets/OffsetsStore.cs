using System.Collections.Concurrent;
using Crossdock.Infrastructure.ChangeLog;
using Crossdock.Messaging.Broker;
using Crossdock.Messaging.Storage;
using Crossdock.Messaging.Topics;
using Microsoft.Extensions.DependencyInjection;
using Microsoft.Extensions.Logging;

namespace Crossdock.Messaging.Groups.Offsets;

/// <summary>
/// A snapshot (null: a tombstone) to write for a key, with its version (increasing per key). For a marker key (types 3 and
/// 4) <see cref="Marker"/> is the encoded value instead (null with a null snapshot: the marker's tombstone).
/// </summary>
internal readonly record struct OffsetWrite(OffsetKey Key, OffsetSnapshot? Snapshot, long Version)
{
    public byte[]? Marker { get; init; }

    public static OffsetWrite ForMarker(OffsetKey key, byte[]? value, long version) => new(key, null, version) { Marker = value };
}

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
    private readonly ConcurrentDictionary<OffsetKey, byte[]> _markers = new();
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

    /// <summary>
    /// The highest version written or waiting to be written for the key in this process (0 when none): a partition state
    /// built again for a key (a group that reads a topic again, a rewind) continues its versions above it, so its writes are
    /// never taken for older ones and skipped.
    /// </summary>
    public long VersionOf(OffsetKey key)
    {
        lock (_pendingLock)
            return Math.Max(_writtenVersions.GetValueOrDefault(key), _pending.TryGetValue(key, out var pending) ? pending.Version : 0);
    }

    /// <summary>The markers (types 3 and 4) left in the topic, with their encoded values: operations whose follow-up is not done.</summary>
    public IReadOnlyList<KeyValuePair<OffsetKey, byte[]>> Markers(byte type) => [.. _markers.Where(kv => kv.Key.Type == type).OrderBy(kv => kv.Key.GroupId)];

    /// <summary>
    /// Every key of a group that has a snapshot (source partitions and dead-letter queue partitions). A reply inbox's read
    /// position (type 5) is never one, even if its inbox id were a group's id.
    /// </summary>
    public IReadOnlyList<OffsetKey> KeysOf(Guid groupId) => [.. _latest.Keys.Where(k => k.GroupId == groupId && OffsetRecord.IsGroupType(k.Type))];

    /// <summary>The groups with a dead letter whose append is not confirmed yet (a crash between deciding and appending). Type 5 keys are not groups.</summary>
    public IReadOnlyList<Guid> GroupsWithPendingDeadLetters() =>
        [.. _latest.Where(kv => OffsetRecord.IsGroupType(kv.Key.Type) && kv.Value.HasPendingDeadLetters).Select(kv => kv.Key.GroupId).Distinct()];

    /// <summary>The read positions of the reply inboxes (type 5): the inbox id, its partition, and the offset below which every reply was read.</summary>
    public IReadOnlyList<(Guid InboxId, Guid PartitionId, long Position)> InboxReadPositions() =>
        [.. _latest.Where(kv => kv.Key.Type == OffsetRecord.InboxReadType).Select(kv => (kv.Key.GroupId, kv.Key.PartitionId, kv.Value.Committed))];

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
                        if (OffsetRecord.IsMarker(key.Type))
                        {
                            if (record.Record.Value is { } marker)
                                _markers[key] = marker;
                            else
                                _markers.TryRemove(key, out _);
                        }
                        else if (record.Record.Value is { } value)
                        {
                            _latest[key] = OffsetRecord.DecodeValue(value, key.Type);
                        }
                        else
                        {
                            _latest.TryRemove(key, out _);
                        }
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
    public Task WriteAsync(OffsetKey key, OffsetSnapshot? snapshot, long version, CancellationToken cancellationToken = default) =>
        WriteAtomicallyAsync([new OffsetWrite(key, snapshot, version)], cancellationToken);

    /// <summary>
    /// Writes several snapshots in the same append: they are handed to the group commit together, so they go out in one
    /// publish to the topic's single partition, which is one record batch (one CRC). After a crash either every one of them is
    /// in the log or none is (MSG 6: a rewind of several partitions, with the dead-letter state it supersedes). Returns once
    /// each is appended (or a newer snapshot of its key).
    /// </summary>
    public async Task WriteAtomicallyAsync(IReadOnlyList<OffsetWrite> writes, CancellationToken cancellationToken = default)
    {
        await EnsureLoadedAsync(cancellationToken);
        var done = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        var waiting = false;
        lock (_pendingLock)
        {
            foreach (var write in writes)
            {
                var (key, snapshot, version) = write;
                if (_writtenVersions.TryGetValue(key, out var written) && written >= version)
                    continue; // a newer snapshot, taken after this one, is already appended
                waiting = true;
                if (_pending.TryGetValue(key, out var pending))
                {
                    if (version > pending.Version)
                        _pending[key] = pending = pending with { Snapshot = snapshot, Marker = write.Marker, Version = version };
                    pending.Waiters.Add(done);
                }
                else
                {
                    _pending[key] = new Pending(snapshot, version, [done]) { Marker = write.Marker };
                }
            }
        }

        if (!waiting)
            return;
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
                OffsetRecord.EncodeKey(kv.Key),
                OffsetRecord.IsMarker(kv.Key.Type) ? kv.Value.Marker : kv.Value.Snapshot is { } s ? OffsetRecord.EncodeValue(s, kv.Key.Type) : null,
                now)).ToList();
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
                    if (OffsetRecord.IsMarker(key.Type))
                    {
                        if (pending.Marker is { } marker)
                            _markers[key] = marker;
                        else
                            _markers.TryRemove(key, out _);
                    }
                    else if (pending.Snapshot is { } snapshot)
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

    private sealed record Pending(OffsetSnapshot? Snapshot, long Version, List<TaskCompletionSource> Waiters)
    {
        public byte[]? Marker { get; init; }
    }

    [LoggerMessage(Level = LogLevel.Information, Message = "Loaded the consumer offsets: {Records} records read, {Keys} group partitions with progress.")]
    private static partial void LogLoaded(ILogger logger, int records, int keys);

    [LoggerMessage(Level = LogLevel.Information, Message = "Created the internal topic {Topic} (compacted).")]
    private static partial void LogCreated(ILogger logger, string topic);
}
