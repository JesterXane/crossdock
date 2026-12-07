using Crossdock.Infrastructure.ChangeLog;
using Crossdock.Messaging.Broker;
using Crossdock.Messaging.Data;
using Crossdock.Messaging.Data.Entities;
using Crossdock.Messaging.Groups.Shadows;
using Microsoft.EntityFrameworkCore;

namespace Crossdock.Messaging.Groups.Replay;

/// <summary>
/// Writes the audit of group actions (MSG 6: messaging_group_actions and its subtype tables): rewinds (with the dead letters
/// they supersede, in the MSG 5 audit), start positions, and shadow creations, removals, comparisons and promotions. Saves
/// go through the change log (rule 7). A rewind's audit is written from its marker and is idempotent: written again after a
/// crash, it finds its action and adds nothing.
/// </summary>
internal sealed class GroupActionAudit(MessagingDbContext db, IActorContext actor, TimeProvider time)
{
    private string Actor => actor.Actor ?? throw new InvalidOperationException("A group action needs an actor.");

    /// <summary>Records a rewind from its marker (once per action id), with the SUPERSEDED dead-letter actions.</summary>
    public async Task RewoundAsync(RewindMarker marker, CancellationToken cancellationToken = default)
    {
        if (await db.GroupActions.AsNoTracking().AnyAsync(a => a.Id == marker.ActionId, cancellationToken))
            return;
        var at = DateTimeOffset.FromUnixTimeMilliseconds(marker.AtMs).UtcDateTime;
        db.GroupActions.Add(new GroupAction { Id = marker.ActionId, GroupId = marker.GroupId, ActionCode = ReplayCodes.Rewound, Actor = marker.Actor, At = at });
        db.Rewinds.Add(new Rewind { ActionId = marker.ActionId, TopicId = marker.TopicId, TargetCode = marker.TargetCode });
        if (marker.TimeMs is { } timeMs)
            db.RewindTimes.Add(new RewindTime { ActionId = marker.ActionId, AtUtc = DateTimeOffset.FromUnixTimeMilliseconds(timeMs).UtcDateTime });
        foreach (var p in marker.Partitions)
        {
            db.RewindPartitions.Add(new RewindPartition
            {
                ActionId = marker.ActionId,
                PartitionId = p.PartitionId,
                FromCommitted = p.FromCommitted,
                ToOffset = p.ToOffset,
                StragglersSkipped = p.StragglersSkipped,
                RetriesCleared = p.RetriesCleared,
                ParksCleared = p.ParksCleared,
            });
        }

        foreach (var id in marker.Waiting)
            db.RewindWaitingPartitions.Add(new RewindWaitingPartition { ActionId = marker.ActionId, PartitionId = id });

        foreach (var letter in marker.Superseded)
        {
            var letterAction = await db.DeadLetterRecords.AsNoTracking().Where(r => r.DeadLetterId == letter.DeadLetterId).Select(r => (Guid?)r.ActionId).SingleOrDefaultAsync(cancellationToken);
            if (letterAction is not { } recorded)
                continue; // never audited as dead-lettered (deleted with its group meanwhile): nothing to resolve
            var action = new DeadLetterAction
            {
                Id = BrokerIds.New(time), GroupId = marker.GroupId, TopicId = letter.SourceTopicId, ActionCode = DeadLetterCodes.Superseded, Actor = marker.Actor, At = at,
            };
            db.DeadLetterActions.Add(action);
            db.DeadLetterSupersedes.Add(new DeadLetterSupersede { ActionId = action.Id, DeadLetterActionId = recorded, RewindActionId = marker.ActionId });
        }

        try
        {
            await db.SaveChangesAsync(cancellationToken);
        }
        catch (DbUpdateException)
        {
            db.ChangeTracker.Clear(); // written by a concurrent reconciliation: the primary key refused the second copy
            if (!await db.GroupActions.AsNoTracking().AnyAsync(a => a.Id == marker.ActionId, cancellationToken))
                throw;
        }
    }

    /// <summary>Stages a start position (not saved): the caller saves it with its own rows. Returns the action id.</summary>
    public Guid StageStartPosition(Guid groupId, Guid topicId, RewindTo start, IReadOnlyList<RewindTarget> positions)
    {
        var action = Stage(groupId, ReplayCodes.StartPosition);
        db.StartPositions.Add(new StartPosition { ActionId = action.Id, TopicId = topicId, PositionCode = CodeOf(start) });
        if (start is RewindTo.Time t)
            db.StartPositionTimes.Add(new StartPositionTime { ActionId = action.Id, AtUtc = t.At.UtcDateTime });
        foreach (var position in positions)
            db.StartPositionPartitions.Add(new StartPositionPartition { ActionId = action.Id, PartitionId = position.PartitionId, Offset = position.Offset });
        return action.Id;
    }

    /// <summary>Stages a shadow's creation (not saved), filed under the live group. Returns the action id.</summary>
    public Guid StageShadowCreated(Guid liveGroupId, Guid shadowGroupId)
    {
        var action = Stage(liveGroupId, ReplayCodes.ShadowCreated);
        db.ShadowCreations.Add(new ShadowCreation { ActionId = action.Id, ShadowGroupId = shadowGroupId, LiveGroupId = liveGroupId });
        return action.Id;
    }

    /// <summary>Stages a shadow's removal (not saved), filed under the live group. Returns the action id.</summary>
    public Guid StageShadowRemoved(Guid liveGroupId, Guid shadowGroupId)
    {
        var action = Stage(liveGroupId, ReplayCodes.ShadowRemoved);
        db.ShadowRemovals.Add(new ShadowRemoval { ActionId = action.Id, ShadowGroupId = shadowGroupId, LiveGroupId = liveGroupId });
        return action.Id;
    }

    /// <summary>Records a comparison run, filed under the live group. Returns the action id.</summary>
    public async Task<Guid> ShadowComparedAsync(Guid liveGroupId, Guid shadowGroupId, ShadowReport report, IReadOnlyCollection<string> ignoredHeaders, CancellationToken cancellationToken = default)
    {
        var action = Stage(liveGroupId, ReplayCodes.ShadowCompared);
        db.ShadowComparisons.Add(new ShadowComparisonRun
        {
            ActionId = action.Id,
            ShadowGroupId = shadowGroupId,
            LiveGroupId = liveGroupId,
            Matches = report.Matches,
            Mismatches = report.Mismatches.Count,
            Missing = report.Missing.Count,
            Extra = report.Extra.Count,
            Duplicates = report.Duplicates,
            LatencyMinMs = report.Latency.MinMs,
            LatencyMedianMs = report.Latency.MedianMs,
            LatencyP95Ms = report.Latency.P95Ms,
            LatencyMaxMs = report.Latency.MaxMs,
        });
        foreach (var header in ignoredHeaders.Distinct(StringComparer.Ordinal))
            db.ShadowComparisonIgnoredHeaders.Add(new ShadowComparisonIgnoredHeader { ActionId = action.Id, HeaderName = header });
        await db.SaveChangesAsync(cancellationToken);
        return action.Id;
    }

    /// <summary>Stages a promotion from its marker (not saved), filed under the promoted group.</summary>
    public void StagePromoted(PromotionMarker marker)
    {
        db.GroupActions.Add(new GroupAction
        {
            Id = marker.ActionId, GroupId = marker.ShadowGroupId, ActionCode = ReplayCodes.Promoted, Actor = marker.Actor,
            At = DateTimeOffset.FromUnixTimeMilliseconds(marker.AtMs).UtcDateTime,
        });
        db.Promotions.Add(new Promotion
        {
            ActionId = marker.ActionId, ShadowGroupId = marker.ShadowGroupId, RetiredLiveGroupId = marker.LiveGroupId, DrainTimeoutMs = marker.DrainTimeoutMs,
            LeasesRevoked = marker.LeasesRevoked,
        });
    }

    /// <summary>
    /// Marks the group's action audit for deletion, without saving (the group is being deleted): its own actions and those of
    /// the live groups its promotions retired, kept until now.
    /// </summary>
    public async Task StageDeleteGroupAsync(Guid groupId, CancellationToken cancellationToken = default)
    {
        var groups = new List<Guid> { groupId };
        for (var i = 0; i < groups.Count; i++)
        {
            var id = groups[i];
            groups.AddRange(await db.Promotions.AsNoTracking().Where(p => p.ShadowGroupId == id).Select(p => p.RetiredLiveGroupId).ToListAsync(cancellationToken));
        }

        foreach (var id in groups)
        {
            foreach (var action in await db.GroupActions.Where(a => a.GroupId == id).ToListAsync(cancellationToken))
            {
                var actionId = action.Id;
                var supersedes = await db.DeadLetterSupersedes.Where(s => s.RewindActionId == actionId).ToListAsync(cancellationToken);
                db.DeadLetterSupersedes.RemoveRange(supersedes);
                foreach (var supersede in supersedes)
                    db.DeadLetterActions.RemoveRange(await db.DeadLetterActions.Where(a => a.Id == supersede.ActionId).ToListAsync(cancellationToken));
                db.RewindTimes.RemoveRange(await db.RewindTimes.Where(r => r.ActionId == actionId).ToListAsync(cancellationToken));
                db.RewindPartitions.RemoveRange(await db.RewindPartitions.Where(r => r.ActionId == actionId).ToListAsync(cancellationToken));
                db.RewindWaitingPartitions.RemoveRange(await db.RewindWaitingPartitions.Where(r => r.ActionId == actionId).ToListAsync(cancellationToken));
                db.Rewinds.RemoveRange(await db.Rewinds.Where(r => r.ActionId == actionId).ToListAsync(cancellationToken));
                db.StartPositionTimes.RemoveRange(await db.StartPositionTimes.Where(r => r.ActionId == actionId).ToListAsync(cancellationToken));
                db.StartPositionPartitions.RemoveRange(await db.StartPositionPartitions.Where(r => r.ActionId == actionId).ToListAsync(cancellationToken));
                db.StartPositions.RemoveRange(await db.StartPositions.Where(r => r.ActionId == actionId).ToListAsync(cancellationToken));
                db.ShadowCreations.RemoveRange(await db.ShadowCreations.Where(r => r.ActionId == actionId).ToListAsync(cancellationToken));
                db.ShadowRemovals.RemoveRange(await db.ShadowRemovals.Where(r => r.ActionId == actionId).ToListAsync(cancellationToken));
                db.ShadowComparisonIgnoredHeaders.RemoveRange(await db.ShadowComparisonIgnoredHeaders.Where(r => r.ActionId == actionId).ToListAsync(cancellationToken));
                db.ShadowComparisons.RemoveRange(await db.ShadowComparisons.Where(r => r.ActionId == actionId).ToListAsync(cancellationToken));
                db.Promotions.RemoveRange(await db.Promotions.Where(r => r.ActionId == actionId).ToListAsync(cancellationToken));
                db.GroupActions.Remove(action);
            }
        }
    }

    public static string CodeOf(RewindTo to) => to switch
    {
        RewindTo.Offsets => ReplayCodes.Offsets,
        RewindTo.Earliest => ReplayCodes.Earliest,
        RewindTo.Latest => ReplayCodes.Latest,
        RewindTo.Time => ReplayCodes.Time,
        _ => throw new ArgumentOutOfRangeException(nameof(to), to, null),
    };

    private GroupAction Stage(Guid groupId, string code)
    {
        var action = new GroupAction { Id = BrokerIds.New(time), GroupId = groupId, ActionCode = code, Actor = Actor, At = time.GetUtcNow().UtcDateTime };
        db.GroupActions.Add(action);
        return action;
    }
}
