using Crossdock.Messaging.Storage;

namespace Crossdock.Messaging.Topics;

/// <summary>
/// A topic: its log configuration, its partition-count bounds, when auto-scaling is on its auto-scaler settings, and (MSG 7)
/// its time to live in milliseconds when it sets one.
/// </summary>
internal sealed record TopicDefinition(Guid Id, string Name, LogConfig Config, PartitionBounds Bounds, AutoscaleSettings? Autoscale, long? TtlMs = null);

/// <summary>The minimum and maximum number of active partitions of a topic.</summary>
internal sealed record PartitionBounds(int MinActive, int MaxActive)
{
    public const int DefaultMinActive = 1;
    public const int DefaultMaxActive = 1024;

    public static PartitionBounds Default { get; } = new(DefaultMinActive, DefaultMaxActive);

    public bool Allows(int activePartitions) => activePartitions >= MinActive && activePartitions <= MaxActive;

    public IReadOnlyList<string> Validate()
    {
        var problems = new List<string>();
        if (MinActive < 1)
            problems.Add("the minimum number of active partitions must be at least 1.");
        if (MaxActive < MinActive)
            problems.Add("the maximum number of active partitions must be at least the minimum.");
        return problems;
    }
}

/// <summary>
/// The auto-scaler settings of a topic (stored in messaging_topic_autoscale; no row means auto-scaling is off). The
/// defaults are the approved MSG 2 values.
/// </summary>
internal sealed record AutoscaleSettings
{
    /// <summary>Load history is kept per second for this long; the moving-average window cannot be longer.</summary>
    public const long MaxWindowMs = 15 * 60 * 1000;

    public static AutoscaleSettings Default { get; } = new();

    public long WindowMs { get; init; } = 60_000;

    public long SplitBytesPerSecond { get; init; } = 1_048_576;

    public long SplitMessagesPerSecond { get; init; } = 1_000;

    public long SplitSustainMs { get; init; } = 60_000;

    public double MergeLoadRatio { get; init; } = 0.25;

    public long MergeSustainMs { get; init; } = 600_000;

    public long CooldownMs { get; init; } = 300_000;

    public double HotKeyRatio { get; init; } = 0.25;

    public double MinSideRatio { get; init; } = 0.30;

    public double MultiWayLoadFactor { get; init; } = 4.0;

    public int MaxSplitWays { get; init; } = 4;

    public int KeySampleSize { get; init; } = 1024;

    /// <summary>The split limit on consumer-lag growth of one partition, in messages per second (MSG 4).</summary>
    public long SplitLagGrowthPerSecond { get; init; } = DefaultSplitLagGrowthPerSecond;

    public const long DefaultSplitLagGrowthPerSecond = 100;

    public IReadOnlyList<string> Validate()
    {
        var problems = new List<string>();
        if (WindowMs < 1000 || WindowMs > MaxWindowMs)
            problems.Add($"the load window must be from 1,000 to {MaxWindowMs:N0} ms.");
        if (SplitBytesPerSecond < 1)
            problems.Add("the split limit in bytes per second must be positive.");
        if (SplitMessagesPerSecond < 1)
            problems.Add("the split limit in messages per second must be positive.");
        if (SplitSustainMs < 0)
            problems.Add("the split sustain time must not be negative.");
        if (!(MergeLoadRatio > 0 && MergeLoadRatio < 1))
            problems.Add("the merge load ratio must be above 0 and below 1.");
        if (MergeSustainMs < 0)
            problems.Add("the merge sustain time must not be negative.");
        if (CooldownMs < 0)
            problems.Add("the cooldown must not be negative.");
        if (!(HotKeyRatio > 0 && HotKeyRatio <= 1))
            problems.Add("the hot-key ratio must be above 0 and at most 1.");
        if (!(MinSideRatio >= 0 && MinSideRatio <= 0.5))
            problems.Add("the minimum side ratio must be from 0 to 0.5.");
        if (!(MultiWayLoadFactor >= 1))
            problems.Add("the multi-way load factor must be at least 1.");
        if (MaxSplitWays is < 2 or > TopicCommands.MaxSplitWays)
            problems.Add($"the most children of one split must be from 2 to {TopicCommands.MaxSplitWays}.");
        if (KeySampleSize < 1)
            problems.Add("the key sample size must be positive.");
        if (SplitLagGrowthPerSecond < 1)
            problems.Add("the split limit on consumer-lag growth per second must be positive.");
        return problems;
    }
}

/// <summary>When and where a partition was sealed: every record it holds is below <see cref="EndOffset"/>.</summary>
internal sealed record PartitionSealInfo(DateTime SealedAt, long EndOffset);

/// <summary>A partition: the hash range it owns, when it was created, its seal (null while active) and its parents.</summary>
internal sealed record PartitionInfo(Guid Id, HashRange Range, DateTime CreatedAt, PartitionSealInfo? Seal, IReadOnlyList<Guid> Parents)
{
    public bool IsActive => Seal is null;
}

/// <summary>Every partition of a topic, sealed ones included, with their lineage.</summary>
internal sealed class TopicLayout
{
    private readonly Dictionary<Guid, PartitionInfo> _byId;
    private readonly Dictionary<Guid, List<Guid>> _children = [];

    public TopicLayout(IEnumerable<PartitionInfo> partitions)
    {
        Partitions = partitions.OrderBy(p => p.CreatedAt).ThenBy(p => p.Id).ToList();
        _byId = Partitions.ToDictionary(p => p.Id);
        Active = Partitions.Where(p => p.IsActive).OrderBy(p => p.Range.Start).ToList();
        foreach (var partition in Partitions)
        {
            foreach (var parent in partition.Parents)
            {
                if (!_children.TryGetValue(parent, out var list))
                    _children[parent] = list = [];
                list.Add(partition.Id);
            }
        }
    }

    /// <summary>Every partition, oldest first.</summary>
    public IReadOnlyList<PartitionInfo> Partitions { get; }

    /// <summary>The active partitions, in hash order. They tile the hash space.</summary>
    public IReadOnlyList<PartitionInfo> Active { get; }

    public PartitionInfo? Find(Guid id) => _byId.GetValueOrDefault(id);

    public IReadOnlyList<Guid> ChildrenOf(Guid id) => _children.TryGetValue(id, out var list) ? list : [];

    /// <summary>The layout after sealing <paramref name="sealedIds"/> and adding <paramref name="created"/>.</summary>
    public TopicLayout With(IReadOnlyDictionary<Guid, PartitionSealInfo> sealedIds, IEnumerable<PartitionInfo> created) =>
        new(Partitions.Select(p => sealedIds.TryGetValue(p.Id, out var seal) ? p with { Seal = seal } : p).Concat(created));
}

internal enum TopicErrorCode
{
    InvalidName,
    InvalidConfig,
    InvalidBounds,
    InvalidAutoscale,
    TopicExists,
    TopicNotFound,
    PartitionNotFound,
    PartitionNotActive,
    NotAdjacent,
    OutOfBounds,
    InvalidSplitPoint,

    /// <summary>MSG 7: the time to live is not a positive whole number of milliseconds.</summary>
    InvalidTtl,
}

/// <summary>An expected failure of a topic command.</summary>
internal sealed record TopicError(TopicErrorCode Code, string Message);
