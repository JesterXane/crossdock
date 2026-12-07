using Crossdock.Infrastructure.ChangeLog;
using Crossdock.Messaging.Broker;
using Crossdock.Messaging.Data;
using Crossdock.Messaging.Data.Entities;
using Crossdock.Messaging.Storage;
using Crossdock.Messaging.Topics;
using Microsoft.EntityFrameworkCore;
using Microsoft.Extensions.DependencyInjection;
using Microsoft.Extensions.Logging;

namespace Crossdock.Messaging.Groups.DeadLetters;

/// <summary>An open dead-letter queue: the source topic it belongs to and its topic (one partition).</summary>
internal sealed record DlqHandle(Guid GroupId, Guid SourceTopicId, TopicLog Topic)
{
    public Guid PartitionId => Topic.Layout.Partitions[0].Id;

    public PartitionLog Log => Topic.Handle(PartitionId)?.Log ?? throw new InvalidOperationException($"Dead-letter queue {Topic.Name} is closed.");
}

/// <summary>
/// The groups' dead-letter queues: one hidden MSG 2 topic per (group, source topic), created on the first dead letter and
/// mapped in messaging_dead_letter_queues. The topic is <c>__dlq.&lt;group&gt;.&lt;source topic&gt;</c> when that name fits
/// and is free, and <c>__dlq.&lt;group id&gt;.&lt;source topic id&gt;</c> (32 hex digits each) otherwise. One partition,
/// auto-scaling off, the DELETE policy with unlimited retention (a letter never disappears under a parked key), and an fsync
/// before each append is acknowledged (the append comes before the source message is acked).
/// </summary>
internal sealed partial class DeadLetterQueues(MessageBroker broker, IServiceScopeFactory scopes, ILogger<DeadLetterQueues> logger)
{
    /// <summary>The prefix of every dead-letter queue topic.</summary>
    public const string TopicPrefix = TopicNames.ReservedPrefix + "dlq.";

    /// <summary>The actor of the broker's own writes (dead letters, completions, DLQ creation).</summary>
    public const string Actor = "system";

    public static LogConfig Config { get; } = LogConfig.Default with
    {
        RetentionMs = long.MaxValue,
        RetentionBytes = null,
        CleanupPolicy = CleanupPolicy.Delete,
        FsyncPolicy = FsyncPolicy.BeforeAcknowledgement,
    };

    private readonly SemaphoreSlim _creating = new(1, 1);

    /// <summary>The readable name, or the id form when the readable one is too long or not a valid name.</summary>
    public static string ReadableName(string group, string sourceTopic) => TopicPrefix + group + "." + sourceTopic;

    public static string IdName(Guid groupId, Guid sourceTopicId) => TopicPrefix + groupId.ToString("N") + "." + sourceTopicId.ToString("N");

    /// <summary>The group's DLQ for the source topic, or null when it has none yet.</summary>
    public async Task<DlqHandle?> FindAsync(Guid groupId, Guid sourceTopicId, CancellationToken cancellationToken = default)
    {
        await using var scope = scopes.CreateAsyncScope();
        var db = scope.ServiceProvider.GetRequiredService<MessagingDbContext>();
        var name = await (
                from q in db.DeadLetterQueues.AsNoTracking()
                join t in db.Topics on q.DlqTopicId equals t.Id
                where q.GroupId == groupId && q.SourceTopicId == sourceTopicId
                select t.Name)
            .SingleOrDefaultAsync(cancellationToken);
        return name is null || await broker.GetTopicAsync(name, cancellationToken) is not { } topic ? null : new DlqHandle(groupId, sourceTopicId, topic);
    }

    /// <summary>Every DLQ of the group.</summary>
    public async Task<IReadOnlyList<DlqHandle>> OfGroupAsync(Guid groupId, CancellationToken cancellationToken = default)
    {
        await using var scope = scopes.CreateAsyncScope();
        var db = scope.ServiceProvider.GetRequiredService<MessagingDbContext>();
        var rows = await (
                from q in db.DeadLetterQueues.AsNoTracking()
                join t in db.Topics on q.DlqTopicId equals t.Id
                where q.GroupId == groupId
                select new { q.SourceTopicId, t.Name })
            .ToListAsync(cancellationToken);
        var handles = new List<DlqHandle>();
        foreach (var row in rows)
        {
            if (await broker.GetTopicAsync(row.Name, cancellationToken) is { } topic)
                handles.Add(new DlqHandle(groupId, row.SourceTopicId, topic));
        }

        return handles;
    }

    /// <summary>The group's DLQ for the source topic, created (topic and mapping, in one transaction) if it has none.</summary>
    public async Task<DlqHandle> GetOrCreateAsync(Guid groupId, string group, Guid sourceTopicId, string sourceTopic, CancellationToken cancellationToken = default)
    {
        if (await FindAsync(groupId, sourceTopicId, cancellationToken) is { } found)
            return found;
        await _creating.WaitAsync(cancellationToken);
        try
        {
            if (await FindAsync(groupId, sourceTopicId, cancellationToken) is { } raced)
                return raced;

            await using var scope = scopes.CreateAsyncScope();
            scope.ServiceProvider.GetRequiredService<ActorContext>().Set(Actor);
            var db = scope.ServiceProvider.GetRequiredService<MessagingDbContext>();
            var name = ReadableName(group, sourceTopic);
            if (!TopicNames.IsValid(name) || await db.Topics.AsNoTracking().AnyAsync(t => t.Name == name, cancellationToken))
                name = IdName(groupId, sourceTopicId);

            var staged = scope.ServiceProvider.GetRequiredService<TopicCommands>().Stage(new CreateTopic(name, Config, 1, new PartitionBounds(1, 1)));
            if (staged.IsFailure)
                throw new InvalidOperationException($"Creating dead-letter queue {name} failed: {staged.Error.Message}");
            db.DeadLetterQueues.Add(new DeadLetterQueue { GroupId = groupId, SourceTopicId = sourceTopicId, DlqTopicId = staged.Value.Id });
            await db.SaveChangesAsync(cancellationToken);
            LogCreated(logger, name, group, sourceTopic);
            var topic = await broker.GetTopicAsync(name, cancellationToken) ?? throw new InvalidOperationException($"Topic {name} was not created.");
            return new DlqHandle(groupId, sourceTopicId, topic);
        }
        finally
        {
            _creating.Release();
        }
    }

    /// <summary>Appends a dead letter; returns its DLQ offset once it is on disk (the DLQ fsyncs before acknowledging).</summary>
    public static async Task<long> AppendAsync(DlqHandle dlq, AppendRecord letter, CancellationToken cancellationToken = default)
    {
        var result = await dlq.Topic.PublishAsync([letter], cancellationToken);
        if (result.IsFailure)
            throw new InvalidOperationException($"Appending a dead letter to {dlq.Topic.Name} failed: {result.Error.Message}");
        return result.Value.Positions[0].Offset;
    }

    /// <summary>The DLQ offset of the letter with this id, searched from <paramref name="from"/> (0 when negative); null when it is not there.</summary>
    public static long? FindById(DlqHandle dlq, Guid id, long from)
    {
        foreach (var record in Read(dlq, Math.Max(0, from)))
        {
            if (DeadLetterFormat.IdOf(record) == id)
                return record.Offset;
        }

        return null;
    }

    /// <summary>The DLQ record at <paramref name="offset"/>; null when there is none.</summary>
    public static LogRecord? ReadAt(PartitionLog log, long offset)
    {
        var read = log.Read(offset, 1);
        return read.IsSuccess ? read.Value.Records.FirstOrDefault(r => r.Offset == offset) : null;
    }

    /// <summary>Every DLQ record from <paramref name="from"/> to the log end, in offset order.</summary>
    public static IEnumerable<LogRecord> Read(DlqHandle dlq, long from = 0)
    {
        var log = dlq.Log;
        var offset = Math.Max(from, log.LogStartOffset);
        while (offset < log.LogEndOffset)
        {
            var read = log.Read(offset, 1024 * 1024);
            if (read.IsFailure)
                yield break;
            foreach (var record in read.Value.Records)
            {
                if (record.Offset >= offset)
                    yield return record;
            }

            if (read.Value.NextOffset <= offset)
                yield break;
            offset = read.Value.NextOffset;
        }
    }

    [LoggerMessage(Level = LogLevel.Information, Message = "Created dead-letter queue {Topic} for group {Group} reading {Source}.")]
    private static partial void LogCreated(ILogger logger, string topic, string group, string source);
}
