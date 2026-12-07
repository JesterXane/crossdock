using Crossdock.Infrastructure.ChangeLog;
using Crossdock.Messaging.Broker;
using Crossdock.Messaging.Data;
using Crossdock.Messaging.Data.Entities;
using Microsoft.EntityFrameworkCore;
using Microsoft.Extensions.DependencyInjection;

namespace Crossdock.Messaging.Groups.DeadLetters;

/// <summary>
/// Writes the audit of dead-letter actions (messaging_dead_letter_actions and its subtype tables), with the actor of the
/// scope. Saves go through the change log (rule 7). The broker's own actions (DEAD_LETTERED, REDRIVE_COMPLETED) are
/// idempotent: written again after a crash, they find the row that exists and add nothing.
/// </summary>
internal sealed class DeadLetterAudit(MessagingDbContext db, IActorContext actor, TimeProvider time)
{
    private string Actor => actor.Actor ?? throw new InvalidOperationException("A dead-letter action needs an actor.");

    /// <summary>Records a dead letter (once per letter id); returns its action id.</summary>
    public async Task<Guid> DeadLetteredAsync(Guid groupId, Guid partitionOfDlq, DecodedDeadLetter letter, CancellationToken cancellationToken = default)
    {
        var h = letter.Headers;
        if (await ActionOfAsync(h.Id, cancellationToken) is { } existing)
            return existing;

        var action = Action(groupId, h.SourceTopicId, DeadLetterCodes.DeadLettered);
        db.DeadLetterRecords.Add(new DeadLetterRecord
        {
            ActionId = action.Id,
            DeadLetterId = h.Id,
            SourcePartitionId = h.SourcePartitionId,
            SourceOffset = h.SourceOffset,
            DlqPartitionId = partitionOfDlq,
            DlqOffset = letter.DlqOffset,
            ReasonCode = DeadLetterFormat.Code(h.Reason),
            Attempts = h.Attempts,
            DeadLetteredAt = DateTimeOffset.FromUnixTimeMilliseconds(letter.DeadLetteredAtMs).UtcDateTime,
        });
        if (h.Detail is not null)
            db.DeadLetterReasonDetails.Add(new DeadLetterReasonDetail { ActionId = action.Id, Detail = h.Detail });
        if (letter.Original.Key is { } key)
            db.DeadLetterKeys.Add(new DeadLetterKey { ActionId = action.Id, Key = key });
        if (h.RedriveActionId is { } redrive)
            db.DeadLetterRedriveOrigins.Add(new DeadLetterRedriveOrigin { ActionId = action.Id, RedriveActionId = redrive });
        try
        {
            await db.SaveChangesAsync(cancellationToken);
        }
        catch (DbUpdateException)
        {
            db.ChangeTracker.Clear();
            return await ActionOfAsync(h.Id, cancellationToken) ?? throw new InvalidOperationException($"Recording dead letter {h.Id} failed.");
        }

        return action.Id;
    }

    /// <summary>Records a redrive: the filter and the letters it sent back. Returns its action id.</summary>
    public async Task<Guid> RedrivenAsync(Guid groupId, Guid topicId, DeadLetterFilter filter, IReadOnlyList<Guid> deadLetterIds, CancellationToken cancellationToken = default)
    {
        var action = Action(groupId, topicId, DeadLetterCodes.Redriven);
        var letterActions = await ActionsOfAsync(deadLetterIds, cancellationToken);
        foreach (var key in filter.Keys ?? [])
            db.RedriveFilterKeys.Add(new RedriveFilterKey { RedriveActionId = action.Id, Key = key });
        if (filter.DeadLetteredIn is { } range)
            db.RedriveFilterTimeRanges.Add(new RedriveFilterTimeRange { RedriveActionId = action.Id, FromUtc = range.From.UtcDateTime, ToUtc = range.To.UtcDateTime });
        if (filter.Reason is { } reason)
            db.RedriveFilterReasons.Add(new RedriveFilterReason { RedriveActionId = action.Id, Text = reason });
        foreach (var partition in filter.SourcePartitions?.Distinct() ?? [])
            db.RedriveFilterPartitions.Add(new RedriveFilterPartition { RedriveActionId = action.Id, SourcePartitionId = partition });
        foreach (var id in filter.DeadLetterIds?.Distinct() ?? [])
        {
            if (await ActionOfAsync(id, cancellationToken) is { } named)
                db.RedriveFilterDeadLetters.Add(new RedriveFilterDeadLetter { RedriveActionId = action.Id, DeadLetterActionId = named });
        }

        foreach (var letterAction in letterActions)
            db.RedriveItems.Add(new RedriveItem { RedriveActionId = action.Id, DeadLetterActionId = letterAction });
        await db.SaveChangesAsync(cancellationToken);
        return action.Id;
    }

    /// <summary>Records that redriven letters were processed (once per letter), in one transaction when it can.</summary>
    public async Task RedrivesCompletedAsync(Guid groupId, IReadOnlyList<RedriveDelivery> redrives, CancellationToken cancellationToken = default)
    {
        foreach (var redrive in redrives)
        {
            var letterAction = await ActionOfAsync(redrive.DeadLetterId, cancellationToken)
                ?? throw new InvalidOperationException($"Dead letter {redrive.DeadLetterId} has no DEAD_LETTERED action.");
            if (await db.RedriveCompletions.AsNoTracking().AnyAsync(c => c.DeadLetterActionId == letterAction, cancellationToken))
                continue;
            var action = Action(groupId, redrive.SourceTopicId, DeadLetterCodes.RedriveCompleted);
            db.RedriveCompletions.Add(new RedriveCompletion { ActionId = action.Id, RedriveActionId = redrive.RedriveActionId, DeadLetterActionId = letterAction });
        }

        try
        {
            await db.SaveChangesAsync(cancellationToken);
        }
        catch (DbUpdateException)
        {
            db.ChangeTracker.Clear(); // a concurrent writer recorded one of them: record the rest one by one
            foreach (var redrive in redrives)
                await RedriveCompletedAsync(groupId, redrive.SourceTopicId, redrive.RedriveActionId, redrive.DeadLetterId, cancellationToken);
        }
    }

    /// <summary>Records that a redriven letter was processed (once per letter).</summary>
    public async Task RedriveCompletedAsync(Guid groupId, Guid topicId, Guid redriveActionId, Guid deadLetterId, CancellationToken cancellationToken = default)
    {
        var letterAction = await ActionOfAsync(deadLetterId, cancellationToken)
            ?? throw new InvalidOperationException($"Dead letter {deadLetterId} has no DEAD_LETTERED action.");
        if (await db.RedriveCompletions.AsNoTracking().AnyAsync(c => c.DeadLetterActionId == letterAction, cancellationToken))
            return;
        var action = Action(groupId, topicId, DeadLetterCodes.RedriveCompleted);
        db.RedriveCompletions.Add(new RedriveCompletion { ActionId = action.Id, RedriveActionId = redriveActionId, DeadLetterActionId = letterAction });
        try
        {
            await db.SaveChangesAsync(cancellationToken);
        }
        catch (DbUpdateException)
        {
            db.ChangeTracker.Clear(); // recorded by a concurrent writer: the unique index refused the second row
        }
    }

    /// <summary>Records a released key: the letter skipped. Returns the action id.</summary>
    public async Task<Guid> ReleasedAsync(Guid groupId, Guid topicId, Guid deadLetterId, CancellationToken cancellationToken = default)
    {
        var letterAction = await ActionOfAsync(deadLetterId, cancellationToken)
            ?? throw new InvalidOperationException($"Dead letter {deadLetterId} has no DEAD_LETTERED action.");
        var action = Action(groupId, topicId, DeadLetterCodes.Released);
        db.DeadLetterReleases.Add(new DeadLetterRelease { ActionId = action.Id, DeadLetterActionId = letterAction });
        await db.SaveChangesAsync(cancellationToken);
        return action.Id;
    }

    /// <summary>Records a discarded letter (once per letter); returns the action id.</summary>
    public async Task<Guid> DiscardedAsync(Guid groupId, Guid topicId, Guid deadLetterId, CancellationToken cancellationToken = default)
    {
        var letterAction = await ActionOfAsync(deadLetterId, cancellationToken)
            ?? throw new InvalidOperationException($"Dead letter {deadLetterId} has no DEAD_LETTERED action.");
        var existing = await db.DeadLetterDiscards.AsNoTracking().Where(d => d.DeadLetterActionId == letterAction).Select(d => (Guid?)d.ActionId).SingleOrDefaultAsync(cancellationToken);
        if (existing is { } done)
            return done;
        var action = Action(groupId, topicId, DeadLetterCodes.Discarded);
        db.DeadLetterDiscards.Add(new DeadLetterDiscard { ActionId = action.Id, DeadLetterActionId = letterAction });
        await db.SaveChangesAsync(cancellationToken);
        return action.Id;
    }

    /// <summary>Marks every audit row of the group for deletion, without saving (the group is being deleted).</summary>
    public async Task StageDeleteGroupAsync(Guid groupId, CancellationToken cancellationToken = default)
    {
        var actions = await db.DeadLetterActions.Where(a => a.GroupId == groupId).ToListAsync(cancellationToken);
        foreach (var action in actions)
        {
            var id = action.Id;
            db.DeadLetterSupersedes.RemoveRange(await db.DeadLetterSupersedes.Where(x => x.ActionId == id).ToListAsync(cancellationToken));
            db.DeadLetterSupersedes.RemoveRange(await db.DeadLetterSupersedes.Where(x => x.DeadLetterActionId == id).ToListAsync(cancellationToken));
            db.RedriveCompletions.RemoveRange(await db.RedriveCompletions.Where(c => c.ActionId == id).ToListAsync(cancellationToken));
            db.DeadLetterReleases.RemoveRange(await db.DeadLetterReleases.Where(r => r.ActionId == id).ToListAsync(cancellationToken));
            db.DeadLetterDiscards.RemoveRange(await db.DeadLetterDiscards.Where(d => d.ActionId == id).ToListAsync(cancellationToken));
            db.RedriveItems.RemoveRange(await db.RedriveItems.Where(i => i.RedriveActionId == id).ToListAsync(cancellationToken));
            db.RedriveFilterKeys.RemoveRange(await db.RedriveFilterKeys.Where(f => f.RedriveActionId == id).ToListAsync(cancellationToken));
            db.RedriveFilterTimeRanges.RemoveRange(await db.RedriveFilterTimeRanges.Where(f => f.RedriveActionId == id).ToListAsync(cancellationToken));
            db.RedriveFilterReasons.RemoveRange(await db.RedriveFilterReasons.Where(f => f.RedriveActionId == id).ToListAsync(cancellationToken));
            db.RedriveFilterPartitions.RemoveRange(await db.RedriveFilterPartitions.Where(f => f.RedriveActionId == id).ToListAsync(cancellationToken));
            db.RedriveFilterDeadLetters.RemoveRange(await db.RedriveFilterDeadLetters.Where(f => f.RedriveActionId == id).ToListAsync(cancellationToken));
            db.DeadLetterRedriveOrigins.RemoveRange(await db.DeadLetterRedriveOrigins.Where(o => o.ActionId == id).ToListAsync(cancellationToken));
            db.DeadLetterReasonDetails.RemoveRange(await db.DeadLetterReasonDetails.Where(d => d.ActionId == id).ToListAsync(cancellationToken));
            db.DeadLetterKeys.RemoveRange(await db.DeadLetterKeys.Where(k => k.ActionId == id).ToListAsync(cancellationToken));
            db.DeadLetterRecords.RemoveRange(await db.DeadLetterRecords.Where(r => r.ActionId == id).ToListAsync(cancellationToken));
        }

        db.DeadLetterActions.RemoveRange(actions);
    }

    /// <summary>The DEAD_LETTERED action of a letter; null when it is not recorded.</summary>
    public Task<Guid?> ActionOfAsync(Guid deadLetterId, CancellationToken cancellationToken = default) =>
        db.DeadLetterRecords.AsNoTracking().Where(r => r.DeadLetterId == deadLetterId).Select(r => (Guid?)r.ActionId).SingleOrDefaultAsync(cancellationToken);

    private async Task<List<Guid>> ActionsOfAsync(IReadOnlyList<Guid> deadLetterIds, CancellationToken cancellationToken)
    {
        var actions = new List<Guid>(deadLetterIds.Count);
        foreach (var id in deadLetterIds)
        {
            actions.Add(await ActionOfAsync(id, cancellationToken)
                ?? throw new InvalidOperationException($"Dead letter {id} has no DEAD_LETTERED action."));
        }

        return actions;
    }

    private DeadLetterAction Action(Guid groupId, Guid topicId, string code)
    {
        var action = new DeadLetterAction { Id = BrokerIds.New(time), GroupId = groupId, TopicId = topicId, ActionCode = code, Actor = Actor, At = time.GetUtcNow().UtcDateTime };
        db.DeadLetterActions.Add(action);
        return action;
    }
}

/// <summary>Runs the broker's own audit writes in a scope of their own, with the actor <c>system</c>.</summary>
internal sealed class DeadLetterAuditSink(IServiceScopeFactory scopes)
{
    public async Task<Guid> DeadLetteredAsync(Guid groupId, Guid dlqPartitionId, DecodedDeadLetter letter, CancellationToken cancellationToken = default)
    {
        await using var scope = scopes.CreateAsyncScope();
        scope.ServiceProvider.GetRequiredService<ActorContext>().Set(DeadLetterQueues.Actor);
        return await scope.ServiceProvider.GetRequiredService<DeadLetterAudit>().DeadLetteredAsync(groupId, dlqPartitionId, letter, cancellationToken);
    }

    public async Task RedrivesCompletedAsync(Guid groupId, IReadOnlyList<RedriveDelivery> redrives, CancellationToken cancellationToken = default)
    {
        await using var scope = scopes.CreateAsyncScope();
        scope.ServiceProvider.GetRequiredService<ActorContext>().Set(DeadLetterQueues.Actor);
        await scope.ServiceProvider.GetRequiredService<DeadLetterAudit>().RedrivesCompletedAsync(groupId, redrives, cancellationToken);
    }
}
