using Crossdock.Messaging.Broker;
using Crossdock.Messaging.Data;
using Crossdock.Messaging.Data.Entities;
using Crossdock.Messaging.Groups.DeadLetters;
using Crossdock.Messaging.Groups.Replay;
using Crossdock.Messaging.Topics;
using Microsoft.EntityFrameworkCore;

namespace Crossdock.Messaging.Groups.Shadows;

/// <summary>
/// The database step of a promotion, after its switch is in <c>__consumer_offsets</c>: one transaction that gives the
/// shadow the live group's definition and retires the live one, then the topics it no longer needs are closed. Idempotent:
/// it does nothing once the promotion's PROMOTED action exists, so the coordinator runs it again at startup while the
/// promotion's marker is left.
/// </summary>
/// <remarks>
/// In order: the shadow's own dead-letter queues (and their audit) and both result sinks are discarded; the shadow link is
/// removed; the shadow takes the live group's settings, subscriptions, retry policies and static members; the live group's
/// dead-letter queue mappings and dead-letter audit move to the shadow's id; the live group's rows are deleted (its group
/// action audit is kept, under its id); the shadow takes the live group's name; the promotion is audited.
/// </remarks>
internal sealed class PromotionStep(MessagingDbContext db, GroupActionAudit actions, DeadLetterAudit deadLetters, TopicCommands topics, MessageBroker broker)
{
    /// <summary>Runs the step for the marker; returns false when it was done already.</summary>
    public async Task<bool> CommitAsync(PromotionMarker marker, CancellationToken cancellationToken = default)
    {
        if (await db.GroupActions.AsNoTracking().AnyAsync(a => a.Id == marker.ActionId, cancellationToken))
            return false;
        var shadowId = marker.ShadowGroupId;
        var liveId = marker.LiveGroupId;
        var live = await db.ConsumerGroups.SingleOrDefaultAsync(g => g.Id == liveId, cancellationToken)
            ?? throw new InvalidOperationException($"Promotion {marker.ActionId}: live group {liveId} is gone but the promotion is not recorded.");
        var shadow = await db.ConsumerGroups.SingleAsync(g => g.Id == shadowId, cancellationToken);

        // The topics to close once the transaction commits: opened now, while their rows exist.
        var shadowDlqs = await db.DeadLetterQueues.Where(q => q.GroupId == shadowId).ToListAsync(cancellationToken);
        var sinks = new List<ResultSink>();
        sinks.AddRange(await db.ResultSinks.Where(s => s.GroupId == shadowId).ToListAsync(cancellationToken));
        sinks.AddRange(await db.ResultSinks.Where(s => s.GroupId == liveId).ToListAsync(cancellationToken));
        var discardedTopicIds = shadowDlqs.Select(q => q.DlqTopicId).Concat(sinks.Select(s => s.TopicId)).ToList();
        var discarded = new List<TopicLog>();
        foreach (var topicId in discardedTopicIds)
        {
            var name = await db.Topics.AsNoTracking().Where(t => t.Id == topicId).Select(t => t.Name).SingleAsync(cancellationToken);
            if (await broker.GetTopicAsync(name, cancellationToken) is { } open)
                discarded.Add(open);
        }

        await using (var transaction = await db.Database.BeginTransactionAsync(cancellationToken))
        {
            // 1. Discard the shadow's own dead-letter queues and audit, both sinks, and the link.
            await deadLetters.StageDeleteGroupAsync(shadowId, cancellationToken);
            db.DeadLetterQueues.RemoveRange(shadowDlqs);
            db.ResultSinks.RemoveRange(sinks);
            foreach (var topicId in discardedTopicIds)
                await topics.StageDeleteAsync(topicId, cancellationToken);
            db.ShadowGroups.RemoveRange(await db.ShadowGroups.Where(s => s.ShadowGroupId == shadowId).ToListAsync(cancellationToken));

            // 2. The shadow takes the live group's settings, subscriptions, retry policies and static members.
            var liveSettings = await db.GroupSettings.AsNoTracking().SingleAsync(s => s.GroupId == liveId, cancellationToken);
            var shadowSettings = await db.GroupSettings.SingleAsync(s => s.GroupId == shadowId, cancellationToken);
            shadowSettings.SessionTimeoutMs = liveSettings.SessionTimeoutMs;
            shadowSettings.VisibilityTimeoutMs = liveSettings.VisibilityTimeoutMs;
            shadowSettings.MaxKeysInFlight = liveSettings.MaxKeysInFlight;

            var livePolicies = await db.SubscriptionRetryPolicies.Where(p => p.GroupId == liveId).ToListAsync(cancellationToken);
            var liveSubscriptions = await db.GroupSubscriptions.Where(s => s.GroupId == liveId).ToListAsync(cancellationToken);
            var shadowPolicies = await db.SubscriptionRetryPolicies.Where(p => p.GroupId == shadowId).ToListAsync(cancellationToken);
            var shadowSubscriptions = await db.GroupSubscriptions.Where(s => s.GroupId == shadowId).ToListAsync(cancellationToken);
            var liveTopics = liveSubscriptions.Select(s => s.TopicId).ToHashSet();
            db.SubscriptionRetryPolicies.RemoveRange(shadowPolicies.Where(p => !liveTopics.Contains(p.TopicId)));
            db.GroupSubscriptions.RemoveRange(shadowSubscriptions.Where(s => !liveTopics.Contains(s.TopicId)));
            foreach (var subscription in liveSubscriptions)
            {
                var policy = livePolicies.SingleOrDefault(p => p.TopicId == subscription.TopicId);
                if (shadowSubscriptions.All(s => s.TopicId != subscription.TopicId))
                    db.GroupSubscriptions.Add(new GroupSubscription { GroupId = shadowId, TopicId = subscription.TopicId });
                var mine = shadowPolicies.SingleOrDefault(p => p.TopicId == subscription.TopicId);
                if (policy is null)
                {
                    if (mine is not null)
                        db.SubscriptionRetryPolicies.Remove(mine);
                }
                else if (mine is null)
                {
                    db.SubscriptionRetryPolicies.Add(RetryPolicyRows.From(shadowId, subscription.TopicId, RetryPolicyRows.ToPolicy(policy)));
                }
                else
                {
                    mine.MaxAttempts = policy.MaxAttempts;
                    mine.InitialBackoffMs = policy.InitialBackoffMs;
                    mine.BackoffMultiplier = policy.BackoffMultiplier;
                    mine.MaxBackoffMs = policy.MaxBackoffMs;
                }
            }

            var liveStatics = await db.GroupStaticMembers.Where(m => m.GroupId == liveId).ToListAsync(cancellationToken);
            var shadowStatics = await db.GroupStaticMembers.Where(m => m.GroupId == shadowId).Select(m => m.InstanceId).ToListAsync(cancellationToken);
            foreach (var member in liveStatics.Where(m => !shadowStatics.Contains(m.InstanceId)))
                db.GroupStaticMembers.Add(new GroupStaticMember { GroupId = shadowId, InstanceId = member.InstanceId });

            // 3. The live group's dead-letter queues and their audit move to the shadow's id; its own rows go.
            var liveDlqs = await db.DeadLetterQueues.Where(q => q.GroupId == liveId).ToListAsync(cancellationToken);
            db.DeadLetterQueues.RemoveRange(liveDlqs);
            foreach (var action in await db.DeadLetterActions.Where(a => a.GroupId == liveId).ToListAsync(cancellationToken))
                action.GroupId = shadowId;
            db.GroupStaticMembers.RemoveRange(liveStatics);
            db.SubscriptionRetryPolicies.RemoveRange(livePolicies);
            db.GroupSubscriptions.RemoveRange(liveSubscriptions);
            db.GroupSettings.RemoveRange(await db.GroupSettings.Where(s => s.GroupId == liveId).ToListAsync(cancellationToken));
            await db.SaveChangesAsync(cancellationToken);

            foreach (var dlq in liveDlqs)
                db.DeadLetterQueues.Add(new DeadLetterQueue { GroupId = shadowId, SourceTopicId = dlq.SourceTopicId, DlqTopicId = dlq.DlqTopicId });
            db.ConsumerGroups.Remove(live);
            await db.SaveChangesAsync(cancellationToken);

            // 4. The shadow takes the live group's name (free now); the promotion is audited.
            shadow.Name = live.Name;
            actions.StagePromoted(marker);
            await db.SaveChangesAsync(cancellationToken);
            await transaction.CommitAsync(cancellationToken);
        }

        foreach (var topic in discarded)
            broker.Remove(topic);
        return true;
    }
}
