using Crossdock.Messaging.Autoscaling;
using Crossdock.Messaging.Storage;
using Crossdock.Messaging.Topics;

namespace Crossdock.Messaging.Broker;

/// <summary>
/// A partition as the broker holds it: its metadata, its open log (null once retention has deleted all the data of a
/// sealed partition and the cleaner retired it) and its write load.
/// </summary>
internal sealed class PartitionHandle(PartitionInfo info, string directory, PartitionLog? log, PartitionLoad load)
{
    private volatile PartitionInfo _info = info;
    private volatile PartitionLog? _log = log;

    public Guid Id => _info.Id;

    public PartitionInfo Info
    {
        get => _info;
        set => _info = value;
    }

    public string Directory => directory;

    public PartitionLog? Log
    {
        get => _log;
        set => _log = value;
    }

    public PartitionLoad Load => load;

    /// <summary>
    /// Serializes store-once deliveries from this partition when it is an exchange log: the message batch and every pointer
    /// it needs are written before the next delivery's batch, so at most the last batch of the partition can be in doubt after
    /// a crash, and each queue holds this partition's pointers in offset order.
    /// </summary>
    public SemaphoreSlim Delivery { get; } = new(1, 1);

    private long _deliveredEnd = -1;

    /// <summary>
    /// For an exchange log partition: every delivery below this offset has all its pointers. -1 until recovery has checked
    /// the partition (the retention hold then keeps everything). Changed only under <see cref="Delivery"/>.
    /// </summary>
    public long DeliveredEnd
    {
        get => Interlocked.Read(ref _deliveredEnd);
        set => Interlocked.Exchange(ref _deliveredEnd, value);
    }

    /// <summary>
    /// True when a delivery from this exchange log partition failed after its batch was stored: the next delivery runs
    /// recovery first, so the missing pointers are written before anything else.
    /// </summary>
    public volatile bool DeliveryInDoubt;
}

/// <summary>
/// The routing map of a topic at one moment: its active partitions in hash order. A key's hash goes to the partition whose
/// range holds it. A map is never changed: a split, a merge or an undone seal publishes a new one and completes
/// <see cref="Superseded"/>, which wakes producers that found a partition sealed.
/// </summary>
internal sealed class PartitionMap
{
    private readonly ulong[] _starts;
    private readonly PartitionHandle[] _handles;
    private readonly Dictionary<Guid, PartitionHandle> _byId;
    private readonly TaskCompletionSource _superseded = new(TaskCreationOptions.RunContinuationsAsynchronously);

    public PartitionMap(long version, IEnumerable<PartitionHandle> active)
    {
        Version = version;
        _handles = active.OrderBy(h => h.Info.Range.Start).ToArray();
        _starts = _handles.Select(h => h.Info.Range.Start).ToArray();
        _byId = _handles.ToDictionary(h => h.Id);
        if (!HashRange.TileTheSpace(_handles.Select(h => h.Info.Range)))
            throw new InvalidOperationException("The active partitions of a topic must tile the hash space with no gaps or overlaps.");
    }

    public long Version { get; }

    /// <summary>The active partitions, in hash order.</summary>
    public IReadOnlyList<PartitionHandle> Active => _handles;

    /// <summary>Completes when a newer map replaces this one.</summary>
    public Task Superseded => _superseded.Task;

    public PartitionHandle Route(ulong hash)
    {
        var index = Array.BinarySearch(_starts, hash);
        return _handles[index >= 0 ? index : ~index - 1];
    }

    public PartitionHandle? Find(Guid id) => _byId.GetValueOrDefault(id);

    public void Supersede() => _superseded.TrySetResult();
}

/// <summary>
/// The sticky partitioner for records without a key (Kafka KIP-480): keyless records go to one active partition until a
/// batch of <see cref="BatchBytes"/> has been sent to it, then to another one picked at random. Batches stay large, and
/// over time the records spread evenly over the partitions.
/// </summary>
internal sealed class StickyPartitioner(int batchBytes, Random random)
{
    /// <summary>The batch size before moving on: 16 KiB, Kafka's batch.size default.</summary>
    public const int DefaultBatchBytes = 16 * 1024;

    private readonly Lock _lock = new();
    private Guid _current;
    private long _filled;

    public int BatchBytes => batchBytes;

    public PartitionHandle Next(PartitionMap map, int recordBytes)
    {
        lock (_lock)
        {
            var handle = map.Find(_current);
            if (handle is null || _filled >= batchBytes)
            {
                handle = Pick(map, handle);
                _current = handle.Id;
                _filled = 0;
            }

            _filled += recordBytes;
            return handle;
        }
    }

    private PartitionHandle Pick(PartitionMap map, PartitionHandle? previous)
    {
        var active = map.Active;
        if (active.Count == 1 || previous is null)
            return active[random.Next(active.Count)];
        var index = random.Next(active.Count - 1); // any partition but the one just filled
        var candidate = active[index];
        return ReferenceEquals(candidate, previous) ? active[active.Count - 1] : candidate;
    }
}
