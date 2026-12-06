namespace Crossdock.Messaging.Data.Entities;

// Broker metadata. The segment logs themselves are files, not tables (see Storage/); these tables describe the topics.

/// <summary>A cleanup policy (reference data): DELETE, COMPACT or DELETE_COMPACT.</summary>
internal sealed class CleanupPolicyDefinition
{
    public string Code { get; set; } = "";
    public string Name { get; set; } = "";
}

/// <summary>An fsync policy (reference data): OS, ACK or PERIODIC.</summary>
internal sealed class FsyncPolicyDefinition
{
    public string Code { get; set; } = "";
    public string Name { get; set; } = "";
}

/// <summary>A topic. Its name is the business key.</summary>
internal sealed class Topic
{
    public Guid Id { get; set; }
    public string Name { get; set; } = "";
}

/// <summary>
/// A topic's log configuration: one row per topic, every setting a typed, required column. Optional settings live in
/// their own subtype tables: <see cref="TopicRetentionBytes"/> (absent = unlimited), <see cref="TopicFlushMessages"/> and
/// <see cref="TopicFlushInterval"/> (the limits of the PERIODIC fsync policy: either or both).
/// </summary>
internal sealed class TopicConfig
{
    public Guid TopicId { get; set; }

    /// <summary>segment.bytes.</summary>
    public int SegmentBytes { get; set; }

    /// <summary>segment.ms.</summary>
    public long SegmentMs { get; set; }

    /// <summary>index.interval.bytes.</summary>
    public int IndexIntervalBytes { get; set; }

    /// <summary>retention.ms.</summary>
    public long RetentionMs { get; set; }

    /// <summary>cleanup.policy.</summary>
    public string CleanupPolicyCode { get; set; } = "";

    /// <summary>delete.retention.ms: how long compaction keeps tombstones.</summary>
    public long DeleteRetentionMs { get; set; }

    /// <summary>min.cleanable.dirty.ratio.</summary>
    public double MinCleanableDirtyRatio { get; set; }

    public string FsyncPolicyCode { get; set; } = "";
}

/// <summary>retention.bytes for a topic that limits its size. No row means unlimited.</summary>
internal sealed class TopicRetentionBytes
{
    public Guid TopicId { get; set; }
    public long RetentionBytes { get; set; }
}

/// <summary>A limit of the PERIODIC fsync policy: flush once this many records were appended since the last flush.</summary>
internal sealed class TopicFlushMessages
{
    public Guid TopicId { get; set; }
    public long Messages { get; set; }
}

/// <summary>A limit of the PERIODIC fsync policy: flush once this many milliseconds have passed since the last flush.</summary>
internal sealed class TopicFlushInterval
{
    public Guid TopicId { get; set; }
    public long IntervalMs { get; set; }
}

/// <summary>
/// The minimum and maximum number of active partitions of a topic. Every topic has a row (default 1 and 1,024). The
/// auto-scaler never goes outside them, and manual splits and merges that would are refused.
/// </summary>
internal sealed class TopicPartitionBounds
{
    public Guid TopicId { get; set; }
    public int MinActive { get; set; }
    public int MaxActive { get; set; }
}

/// <summary>
/// The "auto-scaling on" subtype of a topic: a row exists only for a topic whose partitions are split and merged
/// automatically, and holds every auto-scaler setting as a typed, required column. No row means auto-scaling is off.
/// </summary>
internal sealed class TopicAutoscale
{
    public Guid TopicId { get; set; }

    /// <summary>The moving-average window of the load signals, in milliseconds (60,000).</summary>
    public long WindowMs { get; set; }

    /// <summary>The split limit on write bytes per second of one partition (1,048,576).</summary>
    public long SplitBytesPerSecond { get; set; }

    /// <summary>The split limit on messages per second of one partition (1,000).</summary>
    public long SplitMessagesPerSecond { get; set; }

    /// <summary>How long a partition's load must stay above a limit before it is split, in milliseconds (60,000).</summary>
    public long SplitSustainMs { get; set; }

    /// <summary>Two adjacent partitions merge when their combined load stays under this fraction of the limits (0.25).</summary>
    public double MergeLoadRatio { get; set; }

    /// <summary>How long the combined load must stay under the merge ratio, in milliseconds (600,000).</summary>
    public long MergeSustainMs { get; set; }

    /// <summary>How long a partition created by a split or merge is left alone, in milliseconds (300,000).</summary>
    public long CooldownMs { get; set; }

    /// <summary>A split is declined when one key is at least this fraction of the sampled keys (0.25).</summary>
    public double HotKeyRatio { get; set; }

    /// <summary>A 2-way split needs each side to get at least this fraction of the sampled load (0.30).</summary>
    public double MinSideRatio { get; set; }

    /// <summary>At this many times a limit or more, a partition is split more than 2 ways in one step (4).</summary>
    public double MultiWayLoadFactor { get; set; }

    /// <summary>The most children one automatic split creates (4).</summary>
    public int MaxSplitWays { get; set; }

    /// <summary>The size of the bounded reservoir sample of key hashes kept per partition (1,024).</summary>
    public int KeySampleSize { get; set; }

    /// <summary>
    /// The split limit on consumer-lag growth of one partition, in messages per second (100): the highest growth among the
    /// groups reading the topic, as a moving average over the window.
    /// </summary>
    public long SplitLagGrowthPerSecond { get; set; }
}

/// <summary>
/// A partition of a topic: the contiguous range [HashStart, HashEnd] of the key hash space it owns. Its id (UUIDv7) is
/// also its directory name and is never reused. A partition is active while it has no <see cref="PartitionSeal"/>.
/// Each bound is stored as a signed long with the sign bit flipped (<see cref="Topics.OrderedHash"/>), which keeps the order.
/// </summary>
internal sealed class Partition
{
    public Guid Id { get; set; }
    public Guid TopicId { get; set; }
    public ulong HashStart { get; set; }
    public ulong HashEnd { get; set; }
    public DateTime CreatedAt { get; set; }
}

/// <summary>The "sealed" subtype of a partition: it was split or merged at <see cref="EndOffset"/> and takes no more appends.</summary>
internal sealed class PartitionSeal
{
    public Guid PartitionId { get; set; }
    public DateTime SealedAt { get; set; }

    /// <summary>The partition's log end offset when it was sealed: every record it holds is below this offset.</summary>
    public long EndOffset { get; set; }
}

/// <summary>One parent of a partition created by a split (one parent) or a merge (two parents).</summary>
internal sealed class PartitionLineage
{
    public Guid ChildId { get; set; }
    public Guid ParentId { get; set; }
}

/// <summary>The reference codes, as seeded by the migration.</summary>
internal static class PolicyCodes
{
    public const string Delete = "DELETE";
    public const string Compact = "COMPACT";
    public const string DeleteAndCompact = "DELETE_COMPACT";

    public const string FsyncOperatingSystem = "OS";
    public const string FsyncOnAcknowledgement = "ACK";
    public const string FsyncPeriodic = "PERIODIC";
}
