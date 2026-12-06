namespace Crossdock.Messaging.Storage;

/// <summary>What happens to old data: delete whole segments, compact by key, or both.</summary>
internal enum CleanupPolicy
{
    Delete,
    Compact,
    DeleteAndCompact,
}

/// <summary>When appended data is forced to stable storage. The default leaves it to the operating system.</summary>
internal abstract record FsyncPolicy
{
    /// <summary>Never forced: an append is acknowledged once it is in the page cache. Survives a process crash, not a power loss.</summary>
    public static FsyncPolicy OperatingSystem { get; } = new LeftToOperatingSystem();

    /// <summary>Every append is flushed to disk before it is acknowledged.</summary>
    public static FsyncPolicy BeforeAcknowledgement { get; } = new OnAcknowledgement();

    public sealed record LeftToOperatingSystem : FsyncPolicy;

    public sealed record OnAcknowledgement : FsyncPolicy;

    /// <summary>
    /// Flushed at whichever limit is reached first: <paramref name="Messages"/> records appended since the last flush, or
    /// <paramref name="IntervalMs"/> milliseconds since the last flush (checked on append and on a timer). At least one
    /// limit is set; an unset limit (null) never triggers.
    /// </summary>
    public sealed record Periodic(long? Messages, long? IntervalMs) : FsyncPolicy;
}

/// <summary>
/// The configuration of one partition log. Defaults are Kafka's; each is overridable per topic
/// (stored in messaging_topic_configs).
/// </summary>
internal sealed record LogConfig
{
    public const int DefaultSegmentBytes = 1024 * 1024 * 1024;
    public const long DefaultSegmentMs = 7L * 24 * 60 * 60 * 1000;
    public const int DefaultIndexIntervalBytes = 4096;
    public const long DefaultRetentionMs = 7L * 24 * 60 * 60 * 1000;
    public const long DefaultDeleteRetentionMs = 24L * 60 * 60 * 1000;
    public const double DefaultMinCleanableDirtyRatio = 0.5;

    /// <summary>The smallest segment allowed: room for a batch header and a little data.</summary>
    public const int MinSegmentBytes = 1024;

    public static LogConfig Default { get; } = new();

    /// <summary>segment.bytes: the size of a segment file. Each new segment is created at this size.</summary>
    public int SegmentBytes { get; init; } = DefaultSegmentBytes;

    /// <summary>segment.ms: a segment rolls once its first record is this old.</summary>
    public long SegmentMs { get; init; } = DefaultSegmentMs;

    /// <summary>index.interval.bytes: one offset index entry per this many bytes of batches.</summary>
    public int IndexIntervalBytes { get; init; } = DefaultIndexIntervalBytes;

    /// <summary>retention.ms: closed segments whose newest record is older than this are deleted (delete policy).</summary>
    public long RetentionMs { get; init; } = DefaultRetentionMs;

    /// <summary>retention.bytes: null for unlimited; otherwise the oldest closed segments are deleted while the log is larger.</summary>
    public long? RetentionBytes { get; init; }

    /// <summary>cleanup.policy.</summary>
    public CleanupPolicy CleanupPolicy { get; init; } = CleanupPolicy.Delete;

    /// <summary>delete.retention.ms: how long compaction keeps a tombstone.</summary>
    public long DeleteRetentionMs { get; init; } = DefaultDeleteRetentionMs;

    /// <summary>min.cleanable.dirty.ratio: compaction runs once dirty bytes / all closed bytes reaches this.</summary>
    public double MinCleanableDirtyRatio { get; init; } = DefaultMinCleanableDirtyRatio;

    /// <summary>When appends are forced to disk.</summary>
    public FsyncPolicy FsyncPolicy { get; init; } = FsyncPolicy.OperatingSystem;

    public bool DeletesOldSegments => CleanupPolicy is CleanupPolicy.Delete or CleanupPolicy.DeleteAndCompact;

    public bool Compacts => CleanupPolicy is CleanupPolicy.Compact or CleanupPolicy.DeleteAndCompact;

    /// <summary>The problems with this configuration; empty when it is valid.</summary>
    public IReadOnlyList<string> Validate()
    {
        var problems = new List<string>();
        if (SegmentBytes < MinSegmentBytes)
            problems.Add($"segment.bytes must be at least {MinSegmentBytes}.");
        if (SegmentMs < 1)
            problems.Add("segment.ms must be positive.");
        if (IndexIntervalBytes < 0)
            problems.Add("index.interval.bytes must not be negative.");
        if (RetentionMs < 1)
            problems.Add("retention.ms must be positive.");
        if (RetentionBytes is < 1)
            problems.Add("retention.bytes must be positive when it is set.");
        if (DeleteRetentionMs < 0)
            problems.Add("delete.retention.ms must not be negative.");
        if (MinCleanableDirtyRatio is < 0 or > 1 || double.IsNaN(MinCleanableDirtyRatio))
            problems.Add("min.cleanable.dirty.ratio must be between 0 and 1.");
        if (FsyncPolicy is FsyncPolicy.Periodic periodic)
        {
            if (periodic is { Messages: null, IntervalMs: null })
                problems.Add("a periodic fsync policy needs a flush message count, a flush interval or both.");
            if (periodic.Messages is < 1)
                problems.Add("flush messages must be positive.");
            if (periodic.IntervalMs is < 1)
                problems.Add("flush interval must be positive.");
        }

        return problems;
    }

    /// <summary>Entries an index of one segment can need: at most one per interval, and never more than one per batch.</summary>
    public int IndexCapacity
    {
        get
        {
            var byInterval = SegmentBytes / Math.Max(IndexIntervalBytes, 1);
            var byBatch = SegmentBytes / RecordBatch.MinBatchSize;
            return Math.Min(byInterval, byBatch) + 2;
        }
    }
}
