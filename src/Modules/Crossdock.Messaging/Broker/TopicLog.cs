using System.Collections.Concurrent;
using Crossdock.Contracts;
using Crossdock.Messaging.Autoscaling;
using Crossdock.Messaging.Scheduling;
using Crossdock.Messaging.Storage;
using Crossdock.Messaging.Topics;

namespace Crossdock.Messaging.Broker;

/// <summary>Where one published record went.</summary>
internal readonly record struct RecordPosition(Guid PartitionId, long Offset);

/// <summary>Where each published record went, in the order given.</summary>
internal sealed record PublishResult(IReadOnlyList<RecordPosition> Positions);

internal enum PublishErrorCode
{
    /// <summary>The publish has no records.</summary>
    Empty,

    /// <summary>No topic has that name (or it was deleted).</summary>
    TopicNotFound,

    /// <summary>A record is larger than a whole segment.</summary>
    RecordTooLarge,

    /// <summary>The topic is compacted, and compaction needs a key on every record.</summary>
    KeyRequired,

    /// <summary>MSG 7: a header uses a prefix only the broker may set (<c>__ttl.</c>, <c>__lane</c>, <c>__delay.</c>; MSG 8: <c>__rpc.</c>; MSG 9: <c>__event.</c>).</summary>
    ReservedHeader,

    /// <summary>MSG 7: the message's time to live is not a positive whole number of milliseconds.</summary>
    InvalidTtl,
}

/// <summary>An expected failure of a publish. Nothing was written when it is returned.</summary>
internal sealed record PublishError(PublishErrorCode Code, string Message);

/// <summary>
/// A topic as the broker runs it: one <see cref="PartitionLog"/> per partition in data/messaging/&lt;topic&gt;/&lt;partition-id&gt;/,
/// the routing map of the active partitions, and the topic's current layout (sealed partitions and lineage included).
/// </summary>
/// <remarks>
/// <para>
/// Publishing routes each keyed record by the xxHash64 of its key through the current map, and keyless records through the
/// sticky partitioner, then appends one batch per partition. A partition sealed by a split or merge refuses the append
/// (<see cref="AppendErrorCode.Sealed"/>); the refused records are routed again once the next map is published. The seal
/// and the append share the log's append lock, so a record is either below the seal's end offset or in a child: never lost,
/// never written twice.
/// </para>
/// <para>
/// Splits and merges (<see cref="TopicCommands"/>) hold <see cref="LockStructureAsync"/>: seal the parents, open the
/// children, record both in the database, then publish the new layout and map. If recording fails, the seal is undone.
/// </para>
/// </remarks>
internal sealed class TopicLog : IDisposable
{
    private readonly ConcurrentDictionary<Guid, PartitionHandle> _partitions = new();
    private readonly SemaphoreSlim _structure = new(1, 1);
    private readonly TimeProvider _time;
    private readonly LogCleaner? _cleaner;
    private readonly StickyPartitioner _sticky;
    private volatile TopicDefinition _definition;
    private volatile TopicLayout _layout;
    private volatile PartitionMap _map;
    private volatile bool _closed;
    private long _sealRetries;

    private TopicLog(TopicDefinition definition, TopicLayout layout, string directory, TimeProvider time, LogCleaner? cleaner, StickyPartitioner sticky)
    {
        _definition = definition;
        _layout = layout;
        Directory = directory;
        _time = time;
        _cleaner = cleaner;
        _sticky = sticky;
        _map = null!;
    }

    public Guid Id => _definition.Id;

    public string Name => _definition.Name;

    /// <summary>data/messaging/&lt;topic&gt;.</summary>
    public string Directory { get; }

    public TopicDefinition Definition => _definition;

    /// <summary>Every partition with its seal and lineage, as of the last split or merge.</summary>
    public TopicLayout Layout => _layout;

    public PartitionMap Map => _map;

    public bool IsClosed => _closed;

    public TimeProvider Time => _time;

    /// <summary>How many times a publish found a partition sealed by a split or merge and routed its records again.</summary>
    public long SealRetries => Interlocked.Read(ref _sealRetries);

    public static string PartitionDirectory(string topicDirectory, Guid partitionId) => Path.Combine(topicDirectory, partitionId.ToString("D"));

    /// <summary>
    /// Opens every partition of <paramref name="layout"/>. A sealed partition is sealed again in memory at its recorded end
    /// offset; one whose directory is gone was retired after retention deleted its data, and stays closed.
    /// </summary>
    public static TopicLog Open(
        TopicDefinition definition, TopicLayout layout, string topicDirectory, TimeProvider time, LogCleaner? cleaner, Random? random = null)
    {
        var topic = new TopicLog(definition, layout, topicDirectory, time, cleaner, new StickyPartitioner(StickyPartitioner.DefaultBatchBytes, random ?? new Random()));
        try
        {
            foreach (var partition in layout.Partitions)
            {
                var directory = PartitionDirectory(topicDirectory, partition.Id);
                PartitionLog? log = null;
                if (partition.IsActive || System.IO.Directory.Exists(directory))
                {
                    log = PartitionLog.Open(directory, definition.Config, time);
                    if (partition.Seal is not null)
                        log.Seal();
                    cleaner?.Register(log);
                }

                topic._partitions[partition.Id] = new PartitionHandle(partition, directory, log, NewLoad(partition.Id));
            }

            topic._map = new PartitionMap(0, layout.Active.Select(p => topic._partitions[p.Id]));
            return topic;
        }
        catch
        {
            topic.Dispose();
            throw;
        }
    }

    private static PartitionLoad NewLoad(Guid partitionId) => new(partitionId.GetHashCode());

    public PartitionHandle? Handle(Guid partitionId) => _partitions.GetValueOrDefault(partitionId);

    public IReadOnlyCollection<PartitionHandle> Handles => (IReadOnlyCollection<PartitionHandle>)_partitions.Values;

    // ---- Publish ----

    /// <summary>
    /// Publishes the records: keyed ones to the partition that owns their key's hash, keyless ones through the sticky
    /// partitioner. Records with the same key keep their order. Returns where each record went. <paramref name="batchAttributes"/>
    /// are written on every batch (0, or <see cref="RecordBatch.PointerBatch"/> for the pointers of a queue). MSG 7: when the
    /// topic or <paramref name="expiry"/> sets a TTL, every record is stamped with <c>__ttl.expires-at</c>: now (the broker's
    /// clock) plus the shorter TTL, capped by the stamp's absolute limit.
    /// </summary>
    public async ValueTask<Result<PublishResult, PublishError>> PublishAsync(
        IReadOnlyList<AppendRecord> records, CancellationToken cancellationToken = default, short batchAttributes = 0, ExpiryStamp expiry = default)
    {
        if (records.Count == 0)
            return Fail(PublishErrorCode.Empty, "A publish needs at least one record.");

        var config = _definition.Config;
        if (config.Compacts && records.Any(r => r.Key is null))
            return Fail(PublishErrorCode.KeyRequired, $"Topic '{Name}' is compacted: every record needs a key.");

        var now = NowMs();
        if (expiry.ExpiresAt(now, _definition.TtlMs) is { } expiresAt)
        {
            var header = new RecordHeader(ReservedHeaders.ExpiresAt, ReservedHeaders.EncodeExpiry(expiresAt));
            var stamped = new AppendRecord[records.Count];
            for (var i = 0; i < records.Count; i++)
                stamped[i] = records[i] with { Headers = ReservedHeaders.With(records[i].Headers, header) };
            records = stamped;
        }

        var hashes = new ulong?[records.Count];
        var sizes = new int[records.Count];
        for (var i = 0; i < records.Count; i++)
        {
            var r = records[i];
            hashes[i] = r.Key is null ? null : KeyHash.Of(r.Key);
            sizes[i] = RecordBatch.SizeOf([new LogRecord(0, r.Timestamp ?? now, r.Key, r.Value, r.Headers ?? [])]);
            if (sizes[i] > config.SegmentBytes)
                return Fail(PublishErrorCode.RecordTooLarge, $"Record {i} is {sizes[i]} bytes as a batch; a segment of topic '{Name}' holds {config.SegmentBytes}.");
        }

        var positions = new RecordPosition[records.Count];
        IReadOnlyList<int> pending = Enumerable.Range(0, records.Count).ToList();
        while (true)
        {
            if (_closed)
                return Fail(PublishErrorCode.TopicNotFound, $"Topic '{Name}' was deleted.");

            var map = _map;
            var groups = new Dictionary<PartitionHandle, List<int>>();
            var order = new List<PartitionHandle>();
            foreach (var i in pending)
            {
                var handle = hashes[i] is { } hash ? map.Route(hash) : _sticky.Next(map, sizes[i]);
                if (!groups.TryGetValue(handle, out var group))
                {
                    groups[handle] = group = [];
                    order.Add(handle);
                }

                group.Add(i);
            }

            var retry = new List<int>();
            foreach (var handle in order)
            {
                try
                {
                    if (!AppendGroup(handle, groups[handle], records, hashes, sizes, positions, config.SegmentBytes, retry, batchAttributes))
                        continue;
                }
                catch (ObjectDisposedException) when (_closed)
                {
                    return Fail(PublishErrorCode.TopicNotFound, $"Topic '{Name}' was deleted.");
                }
            }

            if (retry.Count == 0)
                return Result<PublishResult, PublishError>.Success(new PublishResult(positions));

            // Some partitions were sealed by a split or merge: wait for the map that replaces them, then route again.
            Interlocked.Increment(ref _sealRetries);
            retry.Sort();
            pending = retry;
            await map.Superseded.WaitAsync(cancellationToken);
        }
    }

    /// <summary>Appends one partition's records in batches that fit a segment. False (and the rest queued for retry) when the partition is sealed.</summary>
    private bool AppendGroup(
        PartitionHandle handle, List<int> group, IReadOnlyList<AppendRecord> records, ulong?[] hashes, int[] sizes,
        RecordPosition[] positions, int segmentBytes, List<int> retry, short batchAttributes)
    {
        var log = handle.Log ?? throw new InvalidOperationException($"Active partition {handle.Id} has no open log.");
        var start = 0;
        while (start < group.Count)
        {
            var end = start;
            long bytes = 0;
            while (end < group.Count && (end == start || bytes + sizes[group[end]] <= segmentBytes))
                bytes += sizes[group[end++]];

            var chunk = new AppendRecord[end - start];
            for (var i = start; i < end; i++)
                chunk[i - start] = records[group[i]];

            var result = log.Append(chunk, batchAttributes);
            if (result.IsFailure)
            {
                if (result.Error.Code != AppendErrorCode.Sealed)
                    throw new InvalidOperationException($"Append to partition {handle.Id} failed: {result.Error.Message}");
                for (var i = start; i < group.Count; i++)
                    retry.Add(group[i]);
                return false;
            }

            var sampled = new (ulong? Hash, int Bytes)[end - start];
            for (var i = start; i < end; i++)
            {
                positions[group[i]] = new RecordPosition(handle.Id, result.Value.BaseOffset + (i - start));
                var r = records[group[i]];
                sampled[i - start] = (hashes[group[i]], (r.Key?.Length ?? 0) + (r.Value?.Length ?? 0));
            }

            var settings = _definition.Autoscale ?? AutoscaleSettings.Default;
            handle.Load.Record(NowMs(), result.Value.BatchBytes, sampled, settings.WindowMs, settings.KeySampleSize);
            start = end;
        }

        return true;
    }

    /// <summary>
    /// Appends <paramref name="records"/> as one batch to the active partition that owns <paramref name="hash"/>, holding that
    /// partition's delivery lock (<see cref="PartitionHandle.Delivery"/>). On success the lock is still held and the caller
    /// releases it once its delivery is done; on failure it is released. A partition sealed by a split or merge is skipped:
    /// the batch goes to the partition of the next map.
    /// </summary>
    public async ValueTask<Result<(PartitionHandle Handle, AppendResult Append), PublishError>> AppendLockedAsync(
        ulong hash, IReadOnlyList<AppendRecord> records, Func<PartitionHandle, Task>? beforeAppend = null, CancellationToken cancellationToken = default)
    {
        while (true)
        {
            if (_closed)
                return Result<(PartitionHandle, AppendResult), PublishError>.Failure(new PublishError(PublishErrorCode.TopicNotFound, $"Topic '{Name}' was deleted."));

            var map = _map;
            var handle = map.Route(hash);
            await handle.Delivery.WaitAsync(cancellationToken);
            Result<AppendResult, AppendError> result;
            try
            {
                if (beforeAppend is not null)
                    await beforeAppend(handle);
                var log = handle.Log ?? throw new InvalidOperationException($"Active partition {handle.Id} has no open log.");
                result = log.Append(records);
            }
            catch (ObjectDisposedException) when (_closed)
            {
                handle.Delivery.Release();
                return Result<(PartitionHandle, AppendResult), PublishError>.Failure(new PublishError(PublishErrorCode.TopicNotFound, $"Topic '{Name}' was deleted."));
            }
            catch
            {
                handle.Delivery.Release();
                throw;
            }

            if (result.IsSuccess)
            {
                var bytes = records.Sum(r => (r.Key?.Length ?? 0) + (r.Value?.Length ?? 0));
                var settings = _definition.Autoscale ?? AutoscaleSettings.Default;
                handle.Load.Record(NowMs(), result.Value.BatchBytes, [(hash, bytes)], settings.WindowMs, settings.KeySampleSize);
                return Result<(PartitionHandle, AppendResult), PublishError>.Success((handle, result.Value));
            }

            handle.Delivery.Release();
            switch (result.Error.Code)
            {
                case AppendErrorCode.Sealed:
                    Interlocked.Increment(ref _sealRetries);
                    await map.Superseded.WaitAsync(cancellationToken);
                    continue;
                case AppendErrorCode.BatchTooLarge:
                    return Result<(PartitionHandle, AppendResult), PublishError>.Failure(new PublishError(PublishErrorCode.RecordTooLarge, result.Error.Message));
                default:
                    throw new InvalidOperationException($"Append to partition {handle.Id} failed: {result.Error.Message}");
            }
        }
    }

    private static Result<PublishResult, PublishError> Fail(PublishErrorCode code, string message) =>
        Result<PublishResult, PublishError>.Failure(new PublishError(code, message));

    // ---- Splits and merges (called by TopicCommands under the structure lock) ----

    /// <summary>Serializes splits, merges, changes and deletion of this topic.</summary>
    public async Task<IDisposable> LockStructureAsync(CancellationToken cancellationToken = default)
    {
        await _structure.WaitAsync(cancellationToken);
        return new Releaser(_structure);
    }

    /// <summary>Seals an active partition in memory and returns its final end offset. Appends to it are refused from now on.</summary>
    public long Seal(Guid partitionId) =>
        (_partitions[partitionId].Log ?? throw new InvalidOperationException($"Partition {partitionId} has no open log.")).Seal();

    /// <summary>Opens the (empty) logs of new partitions before they are recorded, so recording is the last step that can fail.</summary>
    public IReadOnlyList<PartitionHandle> Prepare(IReadOnlyList<PartitionInfo> created)
    {
        var handles = new List<PartitionHandle>();
        try
        {
            foreach (var partition in created)
            {
                var directory = PartitionDirectory(Directory, partition.Id);
                // A new partition is empty: as an exchange log partition, every delivery from it (none) is complete.
                handles.Add(new PartitionHandle(partition, directory, PartitionLog.Open(directory, _definition.Config, _time), NewLoad(partition.Id)) { DeliveredEnd = 0 });
            }

            return handles;
        }
        catch
        {
            Discard(handles);
            throw;
        }
    }

    /// <summary>Undoes a split or merge that could not be recorded: unseals the parents, deletes the prepared children, wakes producers.</summary>
    public void Abort(IEnumerable<Guid> sealedParents, IReadOnlyList<PartitionHandle> prepared)
    {
        foreach (var parent in sealedParents)
            _partitions[parent].Log?.Unseal();
        Discard(prepared);
        Publish(_layout);
    }

    /// <summary>Makes a recorded split or merge live: the parents' seals and the children join the layout, and the new map is published.</summary>
    public void Complete(IReadOnlyDictionary<Guid, PartitionSealInfo> seals, IReadOnlyList<PartitionHandle> prepared)
    {
        foreach (var handle in prepared)
        {
            _partitions[handle.Id] = handle;
            _cleaner?.Register(handle.Log!);
        }

        foreach (var (id, seal) in seals)
            _partitions[id].Info = _partitions[id].Info with { Seal = seal };

        Publish(_layout.With(seals, prepared.Select(h => h.Info)));
    }

    private void Publish(TopicLayout layout)
    {
        _layout = layout;
        var previous = _map;
        _map = new PartitionMap(previous.Version + 1, layout.Active.Select(p => _partitions[p.Id]));
        previous.Supersede();
    }

    private static void Discard(IEnumerable<PartitionHandle> handles)
    {
        foreach (var handle in handles)
        {
            handle.Log?.Dispose();
            TryDeleteDirectory(handle.Directory);
        }
    }

    /// <summary>Applies a changed definition: a new log configuration reaches every open partition log at once.</summary>
    public void Apply(TopicDefinition definition)
    {
        var configChanged = definition.Config != _definition.Config;
        _definition = definition;
        if (!configChanged)
            return;
        foreach (var handle in _partitions.Values)
            handle.Log?.Reconfigure(definition.Config);
    }

    // ---- Retention of sealed partitions ----

    /// <summary>
    /// Retires every sealed partition whose data retention has deleted entirely: its log is closed and its directory removed.
    /// Its metadata rows stay (lineage). Returns the partitions retired.
    /// </summary>
    public IReadOnlyList<Guid> RetireDrainedPartitions()
    {
        var retired = new List<Guid>();
        if (_closed || !_structure.Wait(0))
            return retired; // a split, merge or deletion is running: try again on the next pass
        try
        {
            foreach (var handle in _partitions.Values)
            {
                if (handle.Info.Seal is not { } seal || handle.Log is not { } log || log.LogStartOffset < seal.EndOffset)
                    continue;
                handle.Log = null;
                _cleaner?.Unregister(log);
                log.Dispose();
                TryDeleteDirectory(handle.Directory);
                retired.Add(handle.Id);
            }
        }
        finally
        {
            _structure.Release();
        }

        return retired;
    }

    // ---- Close ----

    /// <summary>Closes every log cleanly. With <paramref name="deleteFiles"/> (the topic was deleted) the topic's directories are removed too.</summary>
    public void Close(bool deleteFiles)
    {
        _closed = true;
        foreach (var handle in _partitions.Values)
        {
            if (handle.Log is { } log)
            {
                _cleaner?.Unregister(log);
                log.Dispose();
            }

            if (deleteFiles)
                TryDeleteDirectory(handle.Directory);
        }

        if (deleteFiles && System.IO.Directory.Exists(Directory) && !System.IO.Directory.EnumerateFileSystemEntries(Directory).Any())
            TryDeleteDirectory(Directory);
        _map?.Supersede(); // wake producers waiting for a map: they see the topic closed
    }

    public void Dispose() => Close(deleteFiles: false);

    private long NowMs() => _time.GetUtcNow().ToUnixTimeMilliseconds();

    private static void TryDeleteDirectory(string directory)
    {
        try
        {
            if (System.IO.Directory.Exists(directory))
                System.IO.Directory.Delete(directory, recursive: true);
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            // Best effort: a leftover directory holds no partition the broker will open again (ids are never reused).
        }
    }

    private sealed class Releaser(SemaphoreSlim semaphore) : IDisposable
    {
        private int _released;

        public void Dispose()
        {
            if (Interlocked.Exchange(ref _released, 1) == 0)
                semaphore.Release();
        }
    }
}
