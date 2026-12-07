using Crossdock.Contracts;
using Crossdock.Messaging.Data;
using Crossdock.Messaging.Data.Entities;
using Crossdock.Messaging.Storage;
using Microsoft.EntityFrameworkCore;

namespace Crossdock.Messaging.Topics;

/// <summary>
/// Topic names follow Kafka's rules: 1 to 249 characters from [a-zA-Z0-9._-], and not "." or "..". Names that start with
/// <see cref="ReservedPrefix"/> belong to the broker's internal topics (exchange logs and queues), as in Kafka.
/// </summary>
internal static class TopicNames
{
    public const int MaxLength = 249;

    /// <summary>The prefix of internal topic names: user commands refuse it.</summary>
    public const string ReservedPrefix = "__";

    public static bool IsReserved(string? name) => name is not null && name.StartsWith(ReservedPrefix, StringComparison.Ordinal);

    public static bool IsValid(string? name) =>
        !string.IsNullOrEmpty(name)
        && name.Length <= MaxLength
        && name is not "." and not ".."
        && name.All(c => c is (>= 'a' and <= 'z') or (>= 'A' and <= 'Z') or (>= '0' and <= '9') or '.' or '_' or '-');
}

/// <summary>
/// Reads topics, their configuration and their partitions from the messaging tables. Every lookup is a primary key or
/// index search (checked by the query-plan test). Changes go through <see cref="TopicCommands"/>.
/// </summary>
internal sealed class TopicRegistry(MessagingDbContext db)
{
    /// <summary>The topic named <paramref name="name"/>, with its configuration, bounds and auto-scaler settings.</summary>
    public async Task<Result<TopicDefinition, TopicError>> FindAsync(string name, CancellationToken cancellationToken = default)
    {
        var topic = await db.Topics.AsNoTracking().Where(t => t.Name == name).SingleOrDefaultAsync(cancellationToken);
        if (topic is null)
            return Result<TopicDefinition, TopicError>.Failure(new TopicError(TopicErrorCode.TopicNotFound, $"No topic is named '{name}'."));

        var config = await db.TopicConfigs.AsNoTracking().Where(c => c.TopicId == topic.Id).SingleAsync(cancellationToken);
        var retention = await db.TopicRetentionBytes.AsNoTracking().Where(r => r.TopicId == topic.Id).SingleOrDefaultAsync(cancellationToken);
        var flushMessages = await db.TopicFlushMessages.AsNoTracking().Where(f => f.TopicId == topic.Id).SingleOrDefaultAsync(cancellationToken);
        var flushInterval = await db.TopicFlushIntervals.AsNoTracking().Where(f => f.TopicId == topic.Id).SingleOrDefaultAsync(cancellationToken);
        var logConfig = TopicConfigRows.ToLogConfig(config, retention, flushMessages, flushInterval);
        var bounds = await db.TopicPartitionBounds.AsNoTracking().Where(b => b.TopicId == topic.Id).SingleAsync(cancellationToken);
        var autoscale = await db.TopicAutoscales.AsNoTracking().Where(a => a.TopicId == topic.Id).SingleOrDefaultAsync(cancellationToken);
        var ttl = await db.TopicTtls.AsNoTracking().Where(t => t.TopicId == topic.Id).SingleOrDefaultAsync(cancellationToken);

        return Result<TopicDefinition, TopicError>.Success(new TopicDefinition(
            topic.Id,
            topic.Name,
            logConfig,
            new PartitionBounds(bounds.MinActive, bounds.MaxActive),
            autoscale is null ? null : AutoscaleRows.ToSettings(autoscale),
            ttl?.TtlMs));
    }

    /// <summary>Whether a partition with this id exists in any topic (has a messaging_partitions row).</summary>
    public Task<bool> PartitionExistsAsync(Guid partitionId, CancellationToken cancellationToken = default) =>
        db.Partitions.AsNoTracking().AnyAsync(p => p.Id == partitionId, cancellationToken);

    /// <summary>Every partition of the topic, sealed ones included, with seals and lineage.</summary>
    public async Task<TopicLayout> LoadLayoutAsync(Guid topicId, CancellationToken cancellationToken = default)
    {
        var partitions = await db.Partitions.AsNoTracking().Where(p => p.TopicId == topicId).ToListAsync(cancellationToken);
        var seals = await (
                from seal in db.PartitionSeals.AsNoTracking()
                join partition in db.Partitions on seal.PartitionId equals partition.Id
                where partition.TopicId == topicId
                select seal)
            .ToDictionaryAsync(s => s.PartitionId, cancellationToken);
        var lineage = await (
                from link in db.PartitionLineage.AsNoTracking()
                join partition in db.Partitions on link.ChildId equals partition.Id
                where partition.TopicId == topicId
                select link)
            .ToListAsync(cancellationToken);
        var parents = lineage.ToLookup(l => l.ChildId, l => l.ParentId);

        return new TopicLayout(partitions.Select(p => new PartitionInfo(
            p.Id,
            new HashRange(p.HashStart, p.HashEnd),
            DateTime.SpecifyKind(p.CreatedAt, DateTimeKind.Utc),
            seals.TryGetValue(p.Id, out var s) ? new PartitionSealInfo(DateTime.SpecifyKind(s.SealedAt, DateTimeKind.Utc), s.EndOffset) : null,
            parents[p.Id].Order().ToList())));
    }
}

/// <summary>Maps <see cref="AutoscaleSettings"/> to a messaging_topic_autoscale row and back.</summary>
internal static class AutoscaleRows
{
    public static TopicAutoscale From(Guid topicId, AutoscaleSettings settings)
    {
        var row = new TopicAutoscale { TopicId = topicId };
        Apply(row, settings);
        return row;
    }

    /// <summary>Copies the settings onto a row (a tracked row is updated in place).</summary>
    public static void Apply(TopicAutoscale row, AutoscaleSettings settings)
    {
        row.WindowMs = settings.WindowMs;
        row.SplitBytesPerSecond = settings.SplitBytesPerSecond;
        row.SplitMessagesPerSecond = settings.SplitMessagesPerSecond;
        row.SplitSustainMs = settings.SplitSustainMs;
        row.MergeLoadRatio = settings.MergeLoadRatio;
        row.MergeSustainMs = settings.MergeSustainMs;
        row.CooldownMs = settings.CooldownMs;
        row.HotKeyRatio = settings.HotKeyRatio;
        row.MinSideRatio = settings.MinSideRatio;
        row.MultiWayLoadFactor = settings.MultiWayLoadFactor;
        row.MaxSplitWays = settings.MaxSplitWays;
        row.KeySampleSize = settings.KeySampleSize;
        row.SplitLagGrowthPerSecond = settings.SplitLagGrowthPerSecond;
    }

    public static AutoscaleSettings ToSettings(TopicAutoscale row) => new()
    {
        WindowMs = row.WindowMs,
        SplitBytesPerSecond = row.SplitBytesPerSecond,
        SplitMessagesPerSecond = row.SplitMessagesPerSecond,
        SplitSustainMs = row.SplitSustainMs,
        MergeLoadRatio = row.MergeLoadRatio,
        MergeSustainMs = row.MergeSustainMs,
        CooldownMs = row.CooldownMs,
        HotKeyRatio = row.HotKeyRatio,
        MinSideRatio = row.MinSideRatio,
        MultiWayLoadFactor = row.MultiWayLoadFactor,
        MaxSplitWays = row.MaxSplitWays,
        KeySampleSize = row.KeySampleSize,
        SplitLagGrowthPerSecond = row.SplitLagGrowthPerSecond,
    };
}

/// <summary>Maps a <see cref="LogConfig"/> to the configuration rows of a topic and back.</summary>
internal static class TopicConfigRows
{
    public static IEnumerable<object> From(Guid topicId, LogConfig config)
    {
        yield return new TopicConfig
        {
            TopicId = topicId,
            SegmentBytes = config.SegmentBytes,
            SegmentMs = config.SegmentMs,
            IndexIntervalBytes = config.IndexIntervalBytes,
            RetentionMs = config.RetentionMs,
            CleanupPolicyCode = config.CleanupPolicy switch
            {
                CleanupPolicy.Delete => PolicyCodes.Delete,
                CleanupPolicy.Compact => PolicyCodes.Compact,
                _ => PolicyCodes.DeleteAndCompact,
            },
            DeleteRetentionMs = config.DeleteRetentionMs,
            MinCleanableDirtyRatio = config.MinCleanableDirtyRatio,
            FsyncPolicyCode = config.FsyncPolicy switch
            {
                FsyncPolicy.OnAcknowledgement => PolicyCodes.FsyncOnAcknowledgement,
                FsyncPolicy.Periodic => PolicyCodes.FsyncPeriodic,
                _ => PolicyCodes.FsyncOperatingSystem,
            },
        };

        if (config.RetentionBytes is { } bytes)
            yield return new TopicRetentionBytes { TopicId = topicId, RetentionBytes = bytes };
        if (config.FsyncPolicy is FsyncPolicy.Periodic { Messages: { } messages })
            yield return new TopicFlushMessages { TopicId = topicId, Messages = messages };
        if (config.FsyncPolicy is FsyncPolicy.Periodic { IntervalMs: { } intervalMs })
            yield return new TopicFlushInterval { TopicId = topicId, IntervalMs = intervalMs };
    }

    /// <summary>
    /// The engine configuration of a topic's rows. The flush subtype rows must match the fsync policy: PERIODIC has at least
    /// one of them, OS and ACK have none. The database cannot state that rule without a redundant discriminator column, so it
    /// is checked here (and <see cref="From"/> only ever writes matching rows).
    /// </summary>
    public static LogConfig ToLogConfig(TopicConfig config, TopicRetentionBytes? retention, TopicFlushMessages? flushMessages, TopicFlushInterval? flushInterval) => new()
    {
        SegmentBytes = config.SegmentBytes,
        SegmentMs = config.SegmentMs,
        IndexIntervalBytes = config.IndexIntervalBytes,
        RetentionMs = config.RetentionMs,
        RetentionBytes = retention?.RetentionBytes,
        CleanupPolicy = config.CleanupPolicyCode switch
        {
            PolicyCodes.Delete => CleanupPolicy.Delete,
            PolicyCodes.Compact => CleanupPolicy.Compact,
            PolicyCodes.DeleteAndCompact => CleanupPolicy.DeleteAndCompact,
            _ => throw new InvalidOperationException($"Unknown cleanup policy '{config.CleanupPolicyCode}'."),
        },
        DeleteRetentionMs = config.DeleteRetentionMs,
        MinCleanableDirtyRatio = config.MinCleanableDirtyRatio,
        FsyncPolicy = config.FsyncPolicyCode switch
        {
            PolicyCodes.FsyncOperatingSystem => WithoutLimits(FsyncPolicy.OperatingSystem, config, flushMessages, flushInterval),
            PolicyCodes.FsyncOnAcknowledgement => WithoutLimits(FsyncPolicy.BeforeAcknowledgement, config, flushMessages, flushInterval),
            PolicyCodes.FsyncPeriodic when flushMessages is not null || flushInterval is not null =>
                new FsyncPolicy.Periodic(flushMessages?.Messages, flushInterval?.IntervalMs),
            PolicyCodes.FsyncPeriodic => throw new InvalidOperationException(
                $"Topic {config.TopicId} has fsync policy {PolicyCodes.FsyncPeriodic} but neither a flush message count nor a flush interval."),
            _ => throw new InvalidOperationException($"Unknown fsync policy '{config.FsyncPolicyCode}'."),
        },
    };

    private static FsyncPolicy WithoutLimits(FsyncPolicy policy, TopicConfig config, TopicFlushMessages? flushMessages, TopicFlushInterval? flushInterval) =>
        flushMessages is null && flushInterval is null
            ? policy
            : throw new InvalidOperationException(
                $"Topic {config.TopicId} has fsync policy {config.FsyncPolicyCode}, which takes no flush limits, but has a flush message count or interval.");
}
