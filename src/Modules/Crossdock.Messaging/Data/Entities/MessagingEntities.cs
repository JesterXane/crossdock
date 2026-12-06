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
