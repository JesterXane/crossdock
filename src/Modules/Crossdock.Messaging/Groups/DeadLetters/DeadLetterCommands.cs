using Crossdock.Contracts;
using Crossdock.Messaging.Data;
using Crossdock.Messaging.Topics;
using Microsoft.EntityFrameworkCore;

namespace Crossdock.Messaging.Groups.DeadLetters;

/// <summary>
/// The operator's dead-letter commands: list and inspect letters with filters, redrive them, release a parked key and discard
/// a letter. Internal: they return <see cref="Result{T, TError}"/> and have no Contracts type or HTTP endpoint yet. Each
/// action is recorded in the dead-letter audit, with the actor, before the group's state changes, so a crash between the two
/// leaves an audit row for an action that did not happen rather than an action with no audit row.
/// </summary>
/// <remarks>
/// A letter is visible to these commands only once its DEAD_LETTERED audit row exists. The broker appends a letter to the
/// dead-letter queue first and audits it just after (the row needs the letter's offset), so the audit row is the letter's
/// commit point: between the two (or after a crash between them, until the broker writes the row on restart) the letter is
/// not listed or redriven, and inspecting or discarding it answers <see cref="DeadLetterErrorCode.DeadLetterPending"/>.
/// </remarks>
internal sealed class DeadLetterCommands(
    MessagingDbContext db, GroupCoordinator coordinator, DeadLetterQueues queues, DeadLetterAudit audit)
{
    /// <summary>The group's dead-letter queues, by source topic name (null when the source topic was deleted).</summary>
    public async Task<Result<IReadOnlyList<DeadLetterQueueInfo>, DeadLetterError>> HandleAsync(ListDeadLetterQueues command, CancellationToken cancellationToken = default)
    {
        if (await GroupIdAsync(command.Group, cancellationToken) is not { } groupId)
            return GroupNotFound<IReadOnlyList<DeadLetterQueueInfo>>(command.Group);
        var rows = await (
                from q in db.DeadLetterQueues.AsNoTracking()
                join d in db.Topics on q.DlqTopicId equals d.Id
                where q.GroupId == groupId
                select new { q.SourceTopicId, q.DlqTopicId, DlqTopic = d.Name })
            .ToListAsync(cancellationToken);
        var list = new List<DeadLetterQueueInfo>(rows.Count);
        foreach (var row in rows.OrderBy(r => r.DlqTopic, StringComparer.Ordinal))
        {
            var source = await db.Topics.AsNoTracking().Where(t => t.Id == row.SourceTopicId).Select(t => t.Name).SingleOrDefaultAsync(cancellationToken);
            list.Add(new DeadLetterQueueInfo(groupId, row.SourceTopicId, row.DlqTopicId, row.DlqTopic, source));
        }

        return Result<IReadOnlyList<DeadLetterQueueInfo>, DeadLetterError>.Success(list);
    }

    /// <summary>The letters that match the filter, oldest first; resolved ones only when asked for.</summary>
    public async Task<Result<IReadOnlyList<DeadLetter>, DeadLetterError>> HandleAsync(ListDeadLetters command, CancellationToken cancellationToken = default)
    {
        var filter = command.Filter ?? DeadLetterFilter.All;
        if (Invalid<IReadOnlyList<DeadLetter>>(filter) is { } invalid)
            return invalid;
        var opened = await OpenAsync(command.Group, command.Target, cancellationToken);
        if (opened.IsFailure)
            return Result<IReadOnlyList<DeadLetter>, DeadLetterError>.Failure(opened.Error);
        var (_, runtime, dlq) = opened.Value;
        var view = runtime.View(dlq.SourceTopicId)!;
        var letters = (await AuditedAsync(dlq, filter, cancellationToken))
            .Select(l => ToDeadLetter(l, view))
            .Where(l => command.IncludeResolved || l.Status != DeadLetterStatus.Resolved)
            .ToList();
        return Result<IReadOnlyList<DeadLetter>, DeadLetterError>.Success(letters);
    }

    /// <summary>One letter, whatever its status.</summary>
    public async Task<Result<DeadLetter, DeadLetterError>> HandleAsync(InspectDeadLetter command, CancellationToken cancellationToken = default)
    {
        var opened = await OpenAsync(command.Group, command.Target, cancellationToken);
        if (opened.IsFailure)
            return Result<DeadLetter, DeadLetterError>.Failure(opened.Error);
        var (_, runtime, dlq) = opened.Value;
        if (Find(dlq, command.DeadLetterId) is not { } letter)
            return Fail<DeadLetter>(DeadLetterErrorCode.DeadLetterNotFound, $"No dead letter {command.DeadLetterId} is in {dlq.Topic.Name}.");
        if (!await IsAuditedAsync(dlq, letter, cancellationToken))
            return Pending<DeadLetter>(command.DeadLetterId);
        return Result<DeadLetter, DeadLetterError>.Success(ToDeadLetter(letter, runtime.View(dlq.SourceTopicId)!));
    }

    /// <summary>
    /// Sends the open letters that match the filter back to the subscription, for this group only. Refused when the source
    /// topic was deleted or the group no longer reads it.
    /// </summary>
    public async Task<Result<Redriven, DeadLetterError>> HandleAsync(RedriveDeadLetters command, CancellationToken cancellationToken = default)
    {
        if (Invalid<Redriven>(command.Filter) is { } invalid)
            return invalid;
        var opened = await OpenAsync(command.Group, command.Target, cancellationToken);
        if (opened.IsFailure)
            return Result<Redriven, DeadLetterError>.Failure(opened.Error);
        var (groupId, runtime, dlq) = opened.Value;
        if (!await db.Topics.AsNoTracking().AnyAsync(t => t.Id == dlq.SourceTopicId, cancellationToken))
            return Fail<Redriven>(DeadLetterErrorCode.SourceGone, $"The source topic of {dlq.Topic.Name} was deleted: its letters can be listed and discarded, not redriven.");
        if (!runtime.Reads(dlq.SourceTopicId))
            return Fail<Redriven>(DeadLetterErrorCode.NotSubscribed, $"Group '{command.Group}' no longer reads the source of {dlq.Topic.Name}.");

        var view = runtime.View(dlq.SourceTopicId)!;
        var chosen = (await AuditedAsync(dlq, command.Filter, cancellationToken)).Where(l => view.StatusOf(l.DlqOffset) == DeadLetterStatus.Open).ToList();
        if (chosen.Count == 0)
            return Fail<Redriven>(DeadLetterErrorCode.NothingToRedrive, $"No open dead letter in {dlq.Topic.Name} matches the filter.");

        var ids = chosen.Select(l => l.Headers.Id).ToList();
        var actionId = await audit.RedrivenAsync(groupId, dlq.SourceTopicId, command.Filter, ids, cancellationToken);
        var write = runtime.MarkEligible(dlq.SourceTopicId, [.. chosen.Select(l => l.DlqOffset)], actionId);
        await runtime.WriteInOrderAsync([write], cancellationToken);
        return Result<Redriven, DeadLetterError>.Success(new Redriven(actionId, ids));
    }

    /// <summary>Releases a parked key: its held messages resume in order; its letter stays open.</summary>
    public async Task<Result<KeyReleased, DeadLetterError>> HandleAsync(ReleaseKey command, CancellationToken cancellationToken = default)
    {
        var opened = await OpenAsync(command.Group, command.Target, cancellationToken);
        if (opened.IsFailure)
            return Result<KeyReleased, DeadLetterError>.Failure(opened.Error);
        var (groupId, runtime, dlq) = opened.Value;
        if (runtime.ParkedLetter(dlq.SourceTopicId, command.Key, out var pending) is not var (partitionId, deadLetterId))
            return Fail<KeyReleased>(DeadLetterErrorCode.KeyNotParked, $"The key is not parked in the source of {dlq.Topic.Name}.");
        if (pending)
            return Fail<KeyReleased>(DeadLetterErrorCode.DeadLetterPending, "The key's dead letter is not in the dead-letter queue yet; try again in a moment.");

        var actionId = await audit.ReleasedAsync(groupId, dlq.SourceTopicId, deadLetterId, cancellationToken);
        if (runtime.ReleaseKey(partitionId, command.Key, deadLetterId) is not { } write)
            return Fail<KeyReleased>(DeadLetterErrorCode.KeyNotParked, "The key was resumed meanwhile.");
        await runtime.WriteInOrderAsync([write], cancellationToken);
        return Result<KeyReleased, DeadLetterError>.Success(new KeyReleased(actionId, partitionId, deadLetterId));
    }

    /// <summary>Discards an open letter. Refused while a key is parked on it or a redrive is processing it.</summary>
    public async Task<Result<Discarded, DeadLetterError>> HandleAsync(DiscardDeadLetter command, CancellationToken cancellationToken = default)
    {
        var opened = await OpenAsync(command.Group, command.Target, cancellationToken);
        if (opened.IsFailure)
            return Result<Discarded, DeadLetterError>.Failure(opened.Error);
        var (groupId, runtime, dlq) = opened.Value;
        if (Find(dlq, command.DeadLetterId) is not { } letter)
            return Fail<Discarded>(DeadLetterErrorCode.DeadLetterNotFound, $"No dead letter {command.DeadLetterId} is in {dlq.Topic.Name}.");
        if (!await IsAuditedAsync(dlq, letter, cancellationToken))
            return Pending<Discarded>(command.DeadLetterId);
        var view = runtime.View(dlq.SourceTopicId)!;
        if (view.ParkedOn.Contains(letter.Headers.Id))
            return Fail<Discarded>(DeadLetterErrorCode.KeyParked, "A key is parked on this dead letter: release the key or redrive the letter.");
        switch (view.StatusOf(letter.DlqOffset))
        {
            case DeadLetterStatus.Resolved:
                return Fail<Discarded>(DeadLetterErrorCode.AlreadyResolved, $"Dead letter {command.DeadLetterId} is resolved already.");
            case DeadLetterStatus.Redriving:
                return Fail<Discarded>(DeadLetterErrorCode.RedriveInProgress, $"Dead letter {command.DeadLetterId} is being redriven.");
        }

        var actionId = await audit.DiscardedAsync(groupId, dlq.SourceTopicId, letter.Headers.Id, cancellationToken);
        await runtime.WriteInOrderAsync([runtime.Discard(dlq.SourceTopicId, letter.DlqOffset)], cancellationToken);
        return Result<Discarded, DeadLetterError>.Success(new Discarded(actionId, letter.Headers.Id));
    }

    // ---- Helpers ----

    /// <summary>The group (started), and its DLQ for the target, attached to it.</summary>
    private async Task<Result<(Guid GroupId, GroupRuntime Runtime, DlqHandle Dlq), DeadLetterError>> OpenAsync(
        string group, DeadLetterTarget target, CancellationToken cancellationToken)
    {
        if (await GroupIdAsync(group, cancellationToken) is not { } groupId)
            return GroupNotFound<(Guid, GroupRuntime, DlqHandle)>(group);
        Guid? sourceTopicId = target switch
        {
            DeadLetterTarget.Of { Subscription: SubscriptionTarget.Topic t } => TopicNames.IsReserved(t.Name)
                ? null
                : await db.Topics.AsNoTracking().Where(x => x.Name == t.Name).Select(x => (Guid?)x.Id).SingleOrDefaultAsync(cancellationToken),
            DeadLetterTarget.Of { Subscription: SubscriptionTarget.Queue q } =>
                await db.Queues.AsNoTracking().Where(x => x.Name == q.Name).Select(x => (Guid?)x.TopicId).SingleOrDefaultAsync(cancellationToken),
            DeadLetterTarget.Named n => await (
                    from q in db.DeadLetterQueues.AsNoTracking()
                    join d in db.Topics on q.DlqTopicId equals d.Id
                    where q.GroupId == groupId && d.Name == n.DlqTopic
                    select (Guid?)q.SourceTopicId)
                .SingleOrDefaultAsync(cancellationToken),
            _ => throw new ArgumentOutOfRangeException(nameof(target), target, null),
        };
        if (sourceTopicId is not { } topicId)
            return Fail<(Guid, GroupRuntime, DlqHandle)>(DeadLetterErrorCode.TargetNotFound, $"No {target} was found for group '{group}'.");
        if (await queues.FindAsync(groupId, topicId, cancellationToken) is not { } dlq)
            return Fail<(Guid, GroupRuntime, DlqHandle)>(DeadLetterErrorCode.NoDeadLetterQueue, $"Group '{group}' has no dead-letter queue for {target}.");
        var runtime = await coordinator.StartAsync(groupId, cancellationToken)
            ?? throw new InvalidOperationException($"Group '{group}' was deleted meanwhile.");
        if (runtime.Reads(topicId) && !await db.Topics.AsNoTracking().AnyAsync(t => t.Id == topicId, cancellationToken))
            await coordinator.GroupChangedAsync(groupId, cancellationToken); // the source topic was deleted: the group stops reading it
        runtime.AttachDlq(dlq);
        return Result<(Guid, GroupRuntime, DlqHandle), DeadLetterError>.Success((groupId, runtime, dlq));
    }

    /// <summary>The letters that match, in DLQ order; a time range starts at the DLQ's time index.</summary>
    private static IEnumerable<DecodedDeadLetter> Scan(DlqHandle dlq, DeadLetterFilter filter)
    {
        var from = 0L;
        if (filter.DeadLetteredIn is { } range)
        {
            if (dlq.Log.FindOffsetByTimestamp(range.From.ToUnixTimeMilliseconds()) is not { } start)
                yield break;
            from = start;
        }

        foreach (var record in DeadLetterQueues.Read(dlq, from))
        {
            var letter = DeadLetterFormat.Decode(record);
            if (filter.Matches(letter))
                yield return letter;
        }
    }

    /// <summary>
    /// The letters that match and have their DEAD_LETTERED audit row, in DLQ order. One indexed range read of the audit rows
    /// of the DLQ partition from the first match on (the unique index on partition and offset).
    /// </summary>
    private async Task<List<DecodedDeadLetter>> AuditedAsync(DlqHandle dlq, DeadLetterFilter filter, CancellationToken cancellationToken)
    {
        var letters = Scan(dlq, filter).ToList();
        if (letters.Count == 0)
            return letters;
        var (partition, from) = (dlq.PartitionId, letters[0].DlqOffset);
        var audited = (await db.DeadLetterRecords.AsNoTracking()
                .Where(r => r.DlqPartitionId == partition && r.DlqOffset >= from)
                .Select(r => r.DlqOffset)
                .ToListAsync(cancellationToken))
            .ToHashSet();
        return letters.Where(l => audited.Contains(l.DlqOffset)).ToList();
    }

    private Task<bool> IsAuditedAsync(DlqHandle dlq, DecodedDeadLetter letter, CancellationToken cancellationToken)
    {
        var (partition, offset) = (dlq.PartitionId, letter.DlqOffset);
        return db.DeadLetterRecords.AsNoTracking().AnyAsync(r => r.DlqPartitionId == partition && r.DlqOffset == offset, cancellationToken);
    }

    private static Result<T, DeadLetterError> Pending<T>(Guid deadLetterId) where T : notnull =>
        Fail<T>(DeadLetterErrorCode.DeadLetterPending, $"Dead letter {deadLetterId} is being written to its dead-letter queue; try again in a moment.");

    private static DecodedDeadLetter? Find(DlqHandle dlq, Guid id) =>
        DeadLetterQueues.FindById(dlq, id, 0) is { } offset && DeadLetterQueues.ReadAt(dlq.Log, offset) is { } record ? DeadLetterFormat.Decode(record) : null;

    private static DeadLetter ToDeadLetter(DecodedDeadLetter letter, DlqView view)
    {
        var h = letter.Headers;
        return new DeadLetter(
            h.Id, letter.DlqOffset, DateTimeOffset.FromUnixTimeMilliseconds(letter.DeadLetteredAtMs), letter.Original, h.Reason, h.Detail, h.Attempts,
            h.SourceTopicId, h.SourcePartitionId, h.SourceOffset, h.RoutingKey, h.RedriveActionId, view.StatusOf(letter.DlqOffset), view.ParkedOn.Contains(h.Id));
    }

    private Task<Guid?> GroupIdAsync(string name, CancellationToken cancellationToken) =>
        db.ConsumerGroups.AsNoTracking().Where(g => g.Name == name).Select(g => (Guid?)g.Id).SingleOrDefaultAsync(cancellationToken);

    private static Result<T, DeadLetterError>? Invalid<T>(DeadLetterFilter filter) where T : notnull =>
        filter.Validate() is { Count: > 0 } problems ? Fail<T>(DeadLetterErrorCode.InvalidFilter, string.Join(" ", problems)) : null;

    private static Result<T, DeadLetterError> Fail<T>(DeadLetterErrorCode code, string message) where T : notnull =>
        Result<T, DeadLetterError>.Failure(new DeadLetterError(code, message));

    private static Result<T, DeadLetterError> GroupNotFound<T>(string name) where T : notnull =>
        Fail<T>(DeadLetterErrorCode.GroupNotFound, $"No group is named '{name}'.");
}
