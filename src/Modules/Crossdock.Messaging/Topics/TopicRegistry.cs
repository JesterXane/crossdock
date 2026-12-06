using Crossdock.Contracts;
using Crossdock.Messaging.Data;
using Crossdock.Messaging.Data.Entities;
using Crossdock.Messaging.Storage;
using Microsoft.EntityFrameworkCore;

namespace Crossdock.Messaging.Topics;

/// <summary>A topic and the configuration of its logs.</summary>
internal sealed record TopicDefinition(Guid Id, string Name, LogConfig Config);

internal enum TopicErrorCode
{
    InvalidName,
    InvalidConfig,
    AlreadyExists,
    NotFound,
}

/// <summary>An expected failure of a topic operation.</summary>
internal sealed record TopicError(TopicErrorCode Code, string Message);

/// <summary>Topic names follow Kafka's rules: 1 to 249 characters from [a-zA-Z0-9._-], and not "." or "..".</summary>
internal static class TopicNames
{
    public const int MaxLength = 249;

    public static bool IsValid(string? name) =>
        !string.IsNullOrEmpty(name)
        && name.Length <= MaxLength
        && name is not "." and not ".."
        && name.All(c => c is (>= 'a' and <= 'z') or (>= 'A' and <= 'Z') or (>= '0' and <= '9') or '.' or '_' or '-');
}

/// <summary>
/// Creates topics and reads their configuration from the messaging tables. Every lookup is a primary key or unique index
/// search (checked by the query-plan test). Saves go through the change log, so the caller's scope needs an actor.
/// </summary>
internal sealed class TopicRegistry(MessagingDbContext db)
{
    /// <summary>Creates a topic with <paramref name="config"/> (Kafka's defaults when null).</summary>
    public async Task<Result<TopicDefinition, TopicError>> CreateAsync(string name, LogConfig? config = null, CancellationToken cancellationToken = default)
    {
        config ??= LogConfig.Default;
        if (!TopicNames.IsValid(name))
            return Fail(TopicErrorCode.InvalidName, $"'{name}' is not a valid topic name: use 1 to {TopicNames.MaxLength} characters from a-z, A-Z, 0-9, '.', '_' and '-'.");

        var problems = config.Validate();
        if (problems.Count > 0)
            return Fail(TopicErrorCode.InvalidConfig, string.Join(" ", problems));

        if (await db.Topics.AsNoTracking().AnyAsync(t => t.Name == name, cancellationToken))
            return Fail(TopicErrorCode.AlreadyExists, $"Topic '{name}' already exists.");

        var topic = new Topic { Id = Guid.CreateVersion7(), Name = name };
        db.Topics.Add(topic);
        foreach (var row in TopicConfigRows.From(topic.Id, config))
            db.Add(row);

        try
        {
            await db.SaveChangesAsync(cancellationToken);
        }
        catch (DbUpdateException)
        {
            // Another writer created the same name between the check and the save: the unique index refused this one.
            db.ChangeTracker.Clear();
            if (await db.Topics.AsNoTracking().AnyAsync(t => t.Name == name, cancellationToken))
                return Fail(TopicErrorCode.AlreadyExists, $"Topic '{name}' already exists.");
            throw;
        }

        return Result<TopicDefinition, TopicError>.Success(new TopicDefinition(topic.Id, name, config));
    }

    /// <summary>The topic named <paramref name="name"/> and its configuration.</summary>
    public async Task<Result<TopicDefinition, TopicError>> FindAsync(string name, CancellationToken cancellationToken = default)
    {
        var topic = await db.Topics.AsNoTracking().Where(t => t.Name == name).SingleOrDefaultAsync(cancellationToken);
        if (topic is null)
            return Fail(TopicErrorCode.NotFound, $"No topic is named '{name}'.");

        var config = await db.TopicConfigs.AsNoTracking().Where(c => c.TopicId == topic.Id).SingleAsync(cancellationToken);
        var retention = await db.TopicRetentionBytes.AsNoTracking().Where(r => r.TopicId == topic.Id).SingleOrDefaultAsync(cancellationToken);
        var flushMessages = await db.TopicFlushMessages.AsNoTracking().Where(f => f.TopicId == topic.Id).SingleOrDefaultAsync(cancellationToken);
        var flushInterval = await db.TopicFlushIntervals.AsNoTracking().Where(f => f.TopicId == topic.Id).SingleOrDefaultAsync(cancellationToken);

        return Result<TopicDefinition, TopicError>.Success(
            new TopicDefinition(topic.Id, topic.Name, TopicConfigRows.ToLogConfig(config, retention, flushMessages, flushInterval)));
    }

    private static Result<TopicDefinition, TopicError> Fail(TopicErrorCode code, string message) =>
        Result<TopicDefinition, TopicError>.Failure(new TopicError(code, message));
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
