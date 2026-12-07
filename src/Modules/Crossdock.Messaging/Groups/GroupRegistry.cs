using Crossdock.Messaging.Data;
using Crossdock.Messaging.Data.Entities;
using Crossdock.Messaging.Groups.Retries;
using Microsoft.EntityFrameworkCore;

namespace Crossdock.Messaging.Groups;

/// <summary>
/// Reads consumer groups from the messaging tables. Every lookup is a primary key or index search (checked by the query-plan
/// test). Changes go through <see cref="GroupCommands"/>.
/// </summary>
internal sealed class GroupRegistry(MessagingDbContext db)
{
    public async Task<GroupDefinition?> FindAsync(string name, CancellationToken cancellationToken = default)
    {
        var row = await db.ConsumerGroups.AsNoTracking().Where(g => g.Name == name).SingleOrDefaultAsync(cancellationToken);
        return row is null ? null : await DefinitionAsync(row, cancellationToken);
    }

    public async Task<GroupDefinition?> FindAsync(Guid id, CancellationToken cancellationToken = default)
    {
        var row = await db.ConsumerGroups.AsNoTracking().Where(g => g.Id == id).SingleOrDefaultAsync(cancellationToken);
        return row is null ? null : await DefinitionAsync(row, cancellationToken);
    }

    /// <summary>The ids of the groups that read the topic.</summary>
    public Task<List<Guid>> GroupsReadingAsync(Guid topicId, CancellationToken cancellationToken = default) =>
        db.GroupSubscriptions.AsNoTracking().Where(s => s.TopicId == topicId).Select(s => s.GroupId).ToListAsync(cancellationToken);

    private async Task<GroupDefinition> DefinitionAsync(ConsumerGroup row, CancellationToken cancellationToken)
    {
        var settings = await db.GroupSettings.AsNoTracking().Where(s => s.GroupId == row.Id).SingleAsync(cancellationToken);
        var subscriptions = await (
                from s in db.GroupSubscriptions.AsNoTracking()
                join t in db.Topics on s.TopicId equals t.Id
                where s.GroupId == row.Id
                select new { s.TopicId, t.Name })
            .ToListAsync(cancellationToken);
        var topicIds = subscriptions.Select(s => s.TopicId).ToList();
        var queues = new Dictionary<Guid, string>();
        var policies = new Dictionary<Guid, RetryPolicy>();
        foreach (var topicId in topicIds)
        {
            var queue = await db.Queues.AsNoTracking().Where(q => q.TopicId == topicId).Select(q => q.Name).SingleOrDefaultAsync(cancellationToken);
            if (queue is not null)
                queues[topicId] = queue;
            var policy = await db.SubscriptionRetryPolicies.AsNoTracking().Where(p => p.GroupId == row.Id && p.TopicId == topicId).SingleOrDefaultAsync(cancellationToken);
            if (policy is not null)
                policies[topicId] = RetryPolicyRows.ToPolicy(policy);
        }

        var statics = await db.GroupStaticMembers.AsNoTracking().Where(m => m.GroupId == row.Id).Select(m => m.InstanceId).ToListAsync(cancellationToken);
        return new GroupDefinition(
            row.Id,
            row.Name,
            row.CreatedAt,
            GroupSettingsRows.ToSettings(settings),
            [.. subscriptions.OrderBy(s => s.Name, StringComparer.Ordinal).Select(s => new GroupSubscriptionInfo(s.TopicId, s.Name, queues.GetValueOrDefault(s.TopicId))
            {
                Retry = policies.GetValueOrDefault(s.TopicId) ?? RetryPolicy.Default,
            })],
            [.. statics.Order(StringComparer.Ordinal)]);
    }
}

/// <summary>Maps <see cref="ConsumerGroupSettings"/> to and from its row.</summary>
internal static class GroupSettingsRows
{
    public static GroupSettings From(Guid groupId, ConsumerGroupSettings settings) => new()
    {
        GroupId = groupId,
        SessionTimeoutMs = settings.SessionTimeoutMs,
        VisibilityTimeoutMs = settings.VisibilityTimeoutMs,
        MaxKeysInFlight = settings.MaxKeysInFlight,
    };

    public static ConsumerGroupSettings ToSettings(GroupSettings row) => new()
    {
        SessionTimeoutMs = row.SessionTimeoutMs,
        VisibilityTimeoutMs = row.VisibilityTimeoutMs,
        MaxKeysInFlight = row.MaxKeysInFlight,
    };
}

/// <summary>Maps <see cref="RetryPolicy"/> to and from its row.</summary>
internal static class RetryPolicyRows
{
    public static SubscriptionRetryPolicy From(Guid groupId, Guid topicId, RetryPolicy policy) => new()
    {
        GroupId = groupId,
        TopicId = topicId,
        MaxAttempts = policy.MaxAttempts,
        InitialBackoffMs = policy.InitialBackoffMs,
        BackoffMultiplier = policy.BackoffMultiplier,
        MaxBackoffMs = policy.MaxBackoffMs,
    };

    public static RetryPolicy ToPolicy(SubscriptionRetryPolicy row) => new()
    {
        MaxAttempts = row.MaxAttempts,
        InitialBackoffMs = row.InitialBackoffMs,
        BackoffMultiplier = row.BackoffMultiplier,
        MaxBackoffMs = row.MaxBackoffMs,
    };
}
