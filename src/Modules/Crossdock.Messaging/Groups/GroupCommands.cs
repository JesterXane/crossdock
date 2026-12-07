using Crossdock.Contracts;
using Crossdock.Messaging.Broker;
using Crossdock.Messaging.Data;
using Crossdock.Messaging.Data.Entities;
using Crossdock.Messaging.Exchanges;
using Crossdock.Messaging.Groups.DeadLetters;
using Crossdock.Messaging.Groups.Replay;
using Crossdock.Messaging.Groups.Retries;
using Crossdock.Messaging.Topics;
using Microsoft.EntityFrameworkCore;

namespace Crossdock.Messaging.Groups;

/// <summary>
/// The consumer group commands. Each validates like any command and returns a typed error for an expected failure. Saves go
/// through the change log, so the caller's scope needs an actor. Internal to the module (no Contracts type, no HTTP).
/// </summary>
internal sealed class GroupCommands(
    MessagingDbContext db, GroupRegistry registry, GroupCoordinator coordinator, TopicCommands topics, DeadLetterAudit audit, GroupActionAudit actions,
    TimeProvider time)
{
    public async Task<Result<GroupDefinition, GroupError>> HandleAsync(CreateGroup command, CancellationToken cancellationToken = default)
    {
        if (!GroupNames.IsValid(command.Name))
            return InvalidName<GroupDefinition>(command.Name, "group name");
        var settings = command.Settings ?? ConsumerGroupSettings.Default;
        if (Problems(settings.Validate()) is { } problems)
            return Fail<GroupDefinition>(GroupErrorCode.InvalidSettings, problems);
        if (await db.ConsumerGroups.AsNoTracking().AnyAsync(g => g.Name == command.Name, cancellationToken))
            return Exists(command.Name);

        var group = new ConsumerGroup { Id = BrokerIds.New(time), Name = command.Name, CreatedAt = time.GetUtcNow().UtcDateTime };
        db.ConsumerGroups.Add(group);
        db.GroupSettings.Add(GroupSettingsRows.From(group.Id, settings));
        try
        {
            await db.SaveChangesAsync(cancellationToken);
        }
        catch (DbUpdateException)
        {
            // Another writer created the same name between the check and the save: the unique index refused this one.
            db.ChangeTracker.Clear();
            if (await db.ConsumerGroups.AsNoTracking().AnyAsync(g => g.Name == command.Name, cancellationToken))
                return Exists(command.Name);
            throw;
        }

        return Result<GroupDefinition, GroupError>.Success(new GroupDefinition(group.Id, group.Name, group.CreatedAt, settings, [], []));
    }

    public async Task<Result<GroupDefinition, GroupError>> HandleAsync(ChangeGroupSettings command, CancellationToken cancellationToken = default)
    {
        if (Problems(command.Settings.Validate()) is { } problems)
            return Fail<GroupDefinition>(GroupErrorCode.InvalidSettings, problems);
        if (await GroupIdAsync(command.Name, cancellationToken) is not { } groupId)
            return NotFound<GroupDefinition>(command.Name);

        var row = await db.GroupSettings.SingleAsync(s => s.GroupId == groupId, cancellationToken);
        row.SessionTimeoutMs = command.Settings.SessionTimeoutMs;
        row.VisibilityTimeoutMs = command.Settings.VisibilityTimeoutMs;
        row.MaxKeysInFlight = command.Settings.MaxKeysInFlight;
        await db.SaveChangesAsync(cancellationToken);
        await coordinator.GroupChangedAsync(groupId, cancellationToken);
        return Result<GroupDefinition, GroupError>.Success((await registry.FindAsync(groupId, cancellationToken))!);
    }

    /// <summary>
    /// Deletes a group with no live members: its rows and its dead-letter audit (through EF, so the change log records each
    /// one), its dead-letter queues, then a tombstone for each of its <c>__consumer_offsets</c> records.
    /// </summary>
    public async Task<Result<GroupDeleted, GroupError>> HandleAsync(DeleteGroup command, CancellationToken cancellationToken = default)
    {
        if (await GroupIdAsync(command.Name, cancellationToken) is not { } groupId)
            return NotFound<GroupDeleted>(command.Name);
        if (coordinator.HasLiveMembers(groupId))
            return Fail<GroupDeleted>(GroupErrorCode.GroupNotEmpty, $"Group '{command.Name}' has live members; they must leave before it can be deleted.");
        if (await db.ShadowGroups.AsNoTracking().AnyAsync(s => s.ShadowGroupId == groupId, cancellationToken))
            return Fail<GroupDeleted>(GroupErrorCode.HasShadow, $"Group '{command.Name}' is a shadow; remove it with RemoveShadow, which audits it.");
        if (await db.ShadowGroups.AsNoTracking().AnyAsync(s => s.LiveGroupId == groupId, cancellationToken))
            return Fail<GroupDeleted>(GroupErrorCode.HasShadow, $"Group '{command.Name}' has a shadow; remove or promote it first.");
        var deleted = await DeleteRowsAsync(command.Name, cancellationToken);
        if (deleted.IsSuccess)
            await coordinator.ForgetAsync(groupId, cancellationToken);
        return deleted;
    }

    /// <summary>
    /// Deletes the group's rows, its dead-letter audit and mappings (through EF, so the change log records each one), then its
    /// dead-letter queue topics. The caller checks it has no live members.
    /// </summary>
    internal async Task<Result<GroupDeleted, GroupError>> DeleteRowsAsync(string name, CancellationToken cancellationToken = default)
    {
        if (await GroupIdAsync(name, cancellationToken) is not { } groupId)
            return NotFound<GroupDeleted>(name);

        var dlqTopics = await (
                from q in db.DeadLetterQueues.AsNoTracking()
                join t in db.Topics on q.DlqTopicId equals t.Id
                where q.GroupId == groupId
                select t.Name)
            .ToListAsync(cancellationToken);
        await audit.StageDeleteGroupAsync(groupId, cancellationToken);
        await actions.StageDeleteGroupAsync(groupId, cancellationToken);
        db.DeadLetterQueues.RemoveRange(await db.DeadLetterQueues.Where(q => q.GroupId == groupId).ToListAsync(cancellationToken));
        db.SubscriptionRetryPolicies.RemoveRange(await db.SubscriptionRetryPolicies.Where(p => p.GroupId == groupId).ToListAsync(cancellationToken));
        db.GroupStaticMembers.RemoveRange(await db.GroupStaticMembers.Where(m => m.GroupId == groupId).ToListAsync(cancellationToken));
        db.GroupSubscriptions.RemoveRange(await db.GroupSubscriptions.Where(s => s.GroupId == groupId).ToListAsync(cancellationToken));
        db.GroupSettings.RemoveRange(await db.GroupSettings.Where(s => s.GroupId == groupId).ToListAsync(cancellationToken));
        db.ConsumerGroups.RemoveRange(await db.ConsumerGroups.Where(g => g.Id == groupId).ToListAsync(cancellationToken));
        await db.SaveChangesAsync(cancellationToken);
        foreach (var dlq in dlqTopics)
            await topics.DeleteAsync(dlq, cancellationToken);
        return Result<GroupDeleted, GroupError>.Success(new GroupDeleted(groupId, name));
    }

    public async Task<Result<GroupSubscriptionInfo, GroupError>> HandleAsync(Subscribe command, CancellationToken cancellationToken = default)
    {
        if (command.Start is RewindTo.Offsets)
            return Fail<GroupSubscriptionInfo>(GroupErrorCode.InvalidStart, "A subscription starts at the earliest offset, the latest, or a time.");
        if (await GroupIdAsync(command.Group, cancellationToken) is not { } groupId)
            return NotFound<GroupSubscriptionInfo>(command.Group);
        var target = await ResolveAsync(command.Target, cancellationToken);
        if (target.IsFailure)
            return target;

        var info = target.Value;
        if (await db.GroupSubscriptions.AsNoTracking().AnyAsync(s => s.GroupId == groupId && s.TopicId == info.TopicId, cancellationToken))
            return Fail<GroupSubscriptionInfo>(GroupErrorCode.AlreadySubscribed, $"Group '{command.Group}' already reads {command.Target}.");

        if (command.Start is { } start)
        {
            // The start snapshots first, then the rows: a crash between leaves progress for a topic the group does not read,
            // which is what an Unsubscribe leaves too; the next Subscribe with a start replaces it.
            var positions = await coordinator.WriteStartPositionAsync(groupId, info.TopicName, start, cancellationToken);
            actions.StageStartPosition(groupId, info.TopicId, start, positions);
        }

        db.GroupSubscriptions.Add(new GroupSubscription { GroupId = groupId, TopicId = info.TopicId });
        db.SubscriptionRetryPolicies.Add(RetryPolicyRows.From(groupId, info.TopicId, RetryPolicy.Default));
        try
        {
            await db.SaveChangesAsync(cancellationToken);
        }
        catch (DbUpdateException)
        {
            db.ChangeTracker.Clear();
            if (await db.GroupSubscriptions.AsNoTracking().AnyAsync(s => s.GroupId == groupId && s.TopicId == info.TopicId, cancellationToken))
                return Fail<GroupSubscriptionInfo>(GroupErrorCode.AlreadySubscribed, $"Group '{command.Group}' already reads {command.Target}.");
            throw;
        }

        await coordinator.GroupChangedAsync(groupId, cancellationToken);
        return target;
    }

    /// <summary>Sets a subscription's retry policy; returns the subscription with it.</summary>
    public async Task<Result<GroupSubscriptionInfo, GroupError>> HandleAsync(SetRetryPolicy command, CancellationToken cancellationToken = default)
    {
        if (Problems(command.Policy.Validate()) is { } problems)
            return Fail<GroupSubscriptionInfo>(GroupErrorCode.InvalidRetryPolicy, problems);
        if (await GroupIdAsync(command.Group, cancellationToken) is not { } groupId)
            return NotFound<GroupSubscriptionInfo>(command.Group);
        var target = await ResolveAsync(command.Target, cancellationToken);
        if (target.IsFailure)
            return target;

        var topicId = target.Value.TopicId;
        var row = await db.SubscriptionRetryPolicies.SingleOrDefaultAsync(p => p.GroupId == groupId && p.TopicId == topicId, cancellationToken);
        if (row is null)
            return Fail<GroupSubscriptionInfo>(GroupErrorCode.NotSubscribed, $"Group '{command.Group}' does not read {command.Target}.");
        row.MaxAttempts = command.Policy.MaxAttempts;
        row.InitialBackoffMs = command.Policy.InitialBackoffMs;
        row.BackoffMultiplier = command.Policy.BackoffMultiplier;
        row.MaxBackoffMs = command.Policy.MaxBackoffMs;
        await db.SaveChangesAsync(cancellationToken);
        await coordinator.GroupChangedAsync(groupId, cancellationToken);
        return Result<GroupSubscriptionInfo, GroupError>.Success(target.Value with { Retry = command.Policy });
    }

    public async Task<Result<GroupSubscriptionInfo, GroupError>> HandleAsync(Unsubscribe command, CancellationToken cancellationToken = default)
    {
        if (await GroupIdAsync(command.Group, cancellationToken) is not { } groupId)
            return NotFound<GroupSubscriptionInfo>(command.Group);
        var target = await ResolveAsync(command.Target, cancellationToken);
        if (target.IsFailure)
            return target;

        var topicId = target.Value.TopicId;
        var row = await db.GroupSubscriptions.SingleOrDefaultAsync(s => s.GroupId == groupId && s.TopicId == topicId, cancellationToken);
        if (row is null)
            return Fail<GroupSubscriptionInfo>(GroupErrorCode.NotSubscribed, $"Group '{command.Group}' does not read {command.Target}.");
        db.SubscriptionRetryPolicies.RemoveRange(await db.SubscriptionRetryPolicies.Where(p => p.GroupId == groupId && p.TopicId == topicId).ToListAsync(cancellationToken));
        db.GroupSubscriptions.Remove(row);
        await db.SaveChangesAsync(cancellationToken);
        await coordinator.GroupChangedAsync(groupId, cancellationToken);
        return target;
    }

    /// <summary>Records a static member the first time it joins (no change when it is known already).</summary>
    internal async Task RegisterStaticMemberAsync(Guid groupId, string instanceId, CancellationToken cancellationToken = default)
    {
        if (await db.GroupStaticMembers.AsNoTracking().AnyAsync(m => m.GroupId == groupId && m.InstanceId == instanceId, cancellationToken))
            return;
        db.GroupStaticMembers.Add(new GroupStaticMember { GroupId = groupId, InstanceId = instanceId });
        try
        {
            await db.SaveChangesAsync(cancellationToken);
        }
        catch (DbUpdateException)
        {
            // Registered by a concurrent join: the primary key refused the second row, which is the same fact.
            db.ChangeTracker.Clear();
            if (!await db.GroupStaticMembers.AsNoTracking().AnyAsync(m => m.GroupId == groupId && m.InstanceId == instanceId, cancellationToken))
                throw;
        }
    }

    public async Task<Result<string, GroupError>> HandleAsync(RemoveStaticMember command, CancellationToken cancellationToken = default)
    {
        if (await GroupIdAsync(command.Group, cancellationToken) is not { } groupId)
            return NotFound<string>(command.Group);
        var row = await db.GroupStaticMembers.SingleOrDefaultAsync(m => m.GroupId == groupId && m.InstanceId == command.InstanceId, cancellationToken);
        if (row is null)
            return Fail<string>(GroupErrorCode.StaticMemberNotFound, $"Group '{command.Group}' has no static member '{command.InstanceId}'.");
        db.GroupStaticMembers.Remove(row);
        await db.SaveChangesAsync(cancellationToken);
        return Result<string, GroupError>.Success(command.InstanceId);
    }

    internal async Task<Result<GroupSubscriptionInfo, GroupError>> ResolveAsync(SubscriptionTarget target, CancellationToken cancellationToken)
    {
        switch (target)
        {
            case SubscriptionTarget.Topic topic:
                // Internal topics (exchange logs, queues, __consumer_offsets) are not read directly; a queue is subscribed as a queue.
                var row = TopicNames.IsReserved(topic.Name)
                    ? null
                    : await db.Topics.AsNoTracking().Where(t => t.Name == topic.Name).SingleOrDefaultAsync(cancellationToken);
                return row is null
                    ? Fail<GroupSubscriptionInfo>(GroupErrorCode.TopicNotFound, $"No topic a group can read is named '{topic.Name}'.")
                    : Result<GroupSubscriptionInfo, GroupError>.Success(new GroupSubscriptionInfo(row.Id, row.Name, null));
            case SubscriptionTarget.Queue queue:
                var queueRow = await db.Queues.AsNoTracking().Where(q => q.Name == queue.Name).SingleOrDefaultAsync(cancellationToken);
                return queueRow is null
                    ? Fail<GroupSubscriptionInfo>(GroupErrorCode.QueueNotFound, $"No queue is named '{queue.Name}'.")
                    : Result<GroupSubscriptionInfo, GroupError>.Success(new GroupSubscriptionInfo(queueRow.TopicId, ExchangeNames.QueueTopic(queueRow.Name), queueRow.Name));
            default:
                throw new ArgumentOutOfRangeException(nameof(target), target, null);
        }
    }

    private Task<Guid?> GroupIdAsync(string name, CancellationToken cancellationToken) =>
        db.ConsumerGroups.AsNoTracking().Where(g => g.Name == name).Select(g => (Guid?)g.Id).SingleOrDefaultAsync(cancellationToken);

    private static string? Problems(IReadOnlyList<string> problems) => problems.Count == 0 ? null : string.Join(" ", problems);

    private static Result<T, GroupError> Fail<T>(GroupErrorCode code, string message) where T : notnull => Result<T, GroupError>.Failure(new GroupError(code, message));

    private static Result<T, GroupError> NotFound<T>(string name) where T : notnull => Fail<T>(GroupErrorCode.GroupNotFound, $"No group is named '{name}'.");

    private static Result<GroupDefinition, GroupError> Exists(string name) => Fail<GroupDefinition>(GroupErrorCode.GroupExists, $"Group '{name}' already exists.");

    private static Result<T, GroupError> InvalidName<T>(string? name, string what) where T : notnull =>
        Fail<T>(GroupErrorCode.InvalidName, $"'{name}' is not a valid {what}: use 1 to {GroupNames.MaxLength} characters from a-z, A-Z, 0-9, '.', '_' and '-'.");
}
