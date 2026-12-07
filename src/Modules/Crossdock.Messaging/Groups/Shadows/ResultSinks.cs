using Crossdock.Messaging.Broker;
using Crossdock.Messaging.Data;
using Crossdock.Messaging.Data.Entities;
using Crossdock.Messaging.Storage;
using Crossdock.Messaging.Topics;
using Microsoft.EntityFrameworkCore;
using Microsoft.Extensions.DependencyInjection;

namespace Crossdock.Messaging.Groups.Shadows;

/// <summary>
/// The result sinks (MSG 6): one hidden MSG 2 topic per group whose handlers' results are compared, a live group with a
/// shadow and each shadow, mapped in messaging_result_sinks. The topic is <c>__shadow.&lt;group&gt;.results</c> when that
/// name fits and is free, and <c>__shadow.&lt;group id&gt;.results</c> (32 hex digits) otherwise. One partition, auto-scaling
/// off, the DELETE policy with 7 days' retention, and the operating system's fsync: results are diagnostic, and one lost in
/// a crash shows up in the report as missing.
/// </summary>
internal sealed class ResultSinks(MessageBroker broker, IServiceScopeFactory scopes)
{
    public const string TopicPrefix = TopicNames.ReservedPrefix + "shadow.";
    public const string TopicSuffix = ".results";

    public static LogConfig Config { get; } = LogConfig.Default with
    {
        RetentionMs = 7L * 24 * 60 * 60 * 1000,
        RetentionBytes = null,
        CleanupPolicy = CleanupPolicy.Delete,
        FsyncPolicy = FsyncPolicy.OperatingSystem,
    };

    public static string ReadableName(string group) => TopicPrefix + group + TopicSuffix;

    public static string IdName(Guid groupId) => TopicPrefix + groupId.ToString("N") + TopicSuffix;

    /// <summary>
    /// Adds the group's sink (topic rows and mapping) to <paramref name="db"/> without saving, so it is created in the
    /// caller's transaction; nothing when the group has one already. Returns the sink's topic name.
    /// </summary>
    public static async Task<string> StageAsync(MessagingDbContext db, TopicCommands topics, Guid groupId, string group, CancellationToken cancellationToken)
    {
        var existing = await (
                from s in db.ResultSinks.AsNoTracking()
                join t in db.Topics on s.TopicId equals t.Id
                where s.GroupId == groupId
                select t.Name)
            .SingleOrDefaultAsync(cancellationToken);
        if (existing is not null)
            return existing;

        var name = ReadableName(group);
        if (!TopicNames.IsValid(name) || await db.Topics.AsNoTracking().AnyAsync(t => t.Name == name, cancellationToken)
            || db.ChangeTracker.Entries<Topic>().Any(e => e.Entity.Name == name))
            name = IdName(groupId);
        var staged = topics.Stage(new CreateTopic(name, Config, 1, new PartitionBounds(1, 1)));
        if (staged.IsFailure)
            throw new InvalidOperationException($"Creating result sink {name} failed: {staged.Error.Message}");
        db.ResultSinks.Add(new ResultSink { GroupId = groupId, TopicId = staged.Value.Id });
        return name;
    }

    /// <summary>The name of the group's sink topic; null when it has none.</summary>
    public static Task<string?> NameOfAsync(MessagingDbContext db, Guid groupId, CancellationToken cancellationToken) =>
        (from s in db.ResultSinks.AsNoTracking()
         join t in db.Topics on s.TopicId equals t.Id
         where s.GroupId == groupId
         select t.Name).SingleOrDefaultAsync(cancellationToken);

    /// <summary>The group's open sink topic; null when it has none.</summary>
    public async Task<TopicLog?> FindAsync(Guid groupId, CancellationToken cancellationToken = default)
    {
        await using var scope = scopes.CreateAsyncScope();
        var name = await NameOfAsync(scope.ServiceProvider.GetRequiredService<MessagingDbContext>(), groupId, cancellationToken);
        return name is null ? null : await broker.GetTopicAsync(name, cancellationToken);
    }

    /// <summary>Every result in the sink, in the order emitted.</summary>
    public static IEnumerable<HandlerResult> Read(TopicLog sink)
    {
        var log = sink.Handle(sink.Layout.Partitions[0].Id)?.Log;
        if (log is null)
            yield break;
        var offset = log.LogStartOffset;
        while (offset < log.LogEndOffset)
        {
            var read = log.Read(offset, 1024 * 1024);
            if (read.IsFailure)
                yield break;
            foreach (var record in read.Value.Records)
            {
                if (record.Offset >= offset)
                    yield return ResultRecords.Decode(record);
            }

            if (read.Value.NextOffset <= offset)
                yield break;
            offset = read.Value.NextOffset;
        }
    }
}
