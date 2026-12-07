using Crossdock.Messaging.Groups.DeadLetters;
using Crossdock.Messaging.Groups.Offsets;
using Crossdock.Messaging.Storage;
using Microsoft.Extensions.Logging;

namespace Crossdock.Messaging.Groups;

/// <summary>
/// One partition's new position for a rewind: deliver again from <see cref="Offset"/>. With <see cref="FromTimestampMs"/> (a
/// rewind to a time) the offset is the first one stamped at or after that time, and the later messages stamped before it
/// (producers can set timestamps) that were processed already are skipped, so exactly the messages stamped at or after the
/// time are processed again.
/// </summary>
internal sealed record RewindTarget(Guid PartitionId, long Offset, long? FromTimestampMs = null);

/// <summary>What a rewind did in one partition.</summary>
internal sealed record PartitionRewound(
    Guid PartitionId, long FromCommitted, long ToOffset, long? FromTimestampMs, int StragglersSkipped, int RetriesCleared, int ParksCleared);

/// <summary>An open dead letter whose source message a rewind delivers again: it is resolved as superseded, never processed twice.</summary>
internal sealed record SupersededLetter(Guid SourceTopicId, Guid DeadLetterId, long DlqOffset, Guid SourcePartitionId, long SourceOffset);

/// <summary>
/// What a rewind does, decided before anything is written: each partition's reset, the dead letters it supersedes, and the
/// descendant partitions (children of a split or merge) that wait until a reset parent is finished again.
/// </summary>
internal sealed record RewindOutcome(IReadOnlyList<PartitionRewound> Partitions, IReadOnlyList<SupersededLetter> Superseded, IReadOnlyList<Guid> Waiting);

internal enum RewindFailure
{
    /// <summary>A target partition is not one this group reads (or it is a dead-letter queue's).</summary>
    UnknownPartition,

    /// <summary>The same partition is named twice.</summary>
    DuplicatePartition,

    /// <summary>A dead letter of an affected partition is decided but not in its queue yet; try again in a moment.</summary>
    DeadLetterPending,
}

/// <summary>A rewind the runtime refused; nothing changed.</summary>
internal sealed record RewindRefused(RewindFailure Code, string Message);

/// <summary>
/// Rewind (MSG 6).
/// </summary>
/// <remarks>
/// <para>
/// <b>Cooperative.</b> Only the partitions a rewind touches pause: the target partitions, the descendants of a sealed target
/// that becomes unfinished again (they wait for it, as after a split or merge), and the dead-letter queue partition of each
/// affected topic. Their leased messages are revoked (a later ack of one is refused as stale) and their read-ahead dropped.
/// Every other partition keeps delivering throughout.
/// </para>
/// <para>
/// <b>Atomic.</b> The new state is decided from a copy of the old one while the partitions are paused, then every new
/// snapshot (each partition, and each dead-letter queue whose letters it supersedes) is appended to <c>__consumer_offsets</c>
/// in one record batch: after a crash the rewind either happened whole or not at all. Only then are the partitions rebuilt
/// from those snapshots, exactly as a restart would rebuild them, and resumed.
/// </para>
/// <para>
/// <b>MSG 5 state.</b> Retry counts of the messages delivered again are cleared. A key parked on a message delivered again is
/// unparked, and that message's open dead letter is resolved as superseded (the caller audits it), so it is never processed
/// both from the log and from its dead-letter queue. Parks on messages that stay processed are kept.
/// </para>
/// </remarks>
internal sealed partial class GroupRuntime
{
    private readonly SemaphoreSlim _rewinding = new(1, 1);

    /// <summary>
    /// Rewinds the partitions to the targets (offsets already checked against each log by the caller). <paramref name="beforeWrite"/>
    /// runs once the outcome is decided and before anything is written. <paramref name="alsoWrite"/> gives records to append
    /// in the same record batch as the new snapshots (the rewind's marker, so its audit can be finished after a crash).
    /// Returns the outcome, or why it was refused (nothing changed).
    /// </summary>
    public async Task<Crossdock.Contracts.Result<RewindOutcome, RewindRefused>> RewindAsync(
        IReadOnlyList<RewindTarget> targets, Func<RewindOutcome, Task>? beforeWrite = null, Func<RewindOutcome, IReadOnlyList<OffsetWrite>>? alsoWrite = null,
        CancellationToken cancellationToken = default)
    {
        if (targets.Select(t => t.PartitionId).Distinct().Count() != targets.Count)
            return Refuse(RewindFailure.DuplicatePartition, "A partition is named more than once.");

        await PumpDeadLettersAsync(cancellationToken); // letters decided before the rewind are written first
        await _rewinding.WaitAsync(cancellationToken);
        await _pump.WaitAsync(cancellationToken);
        try
        {
            Plan plan;
            lock (_lock)
            {
                if (Prepare(targets) is { } refused)
                    return Crossdock.Contracts.Result<RewindOutcome, RewindRefused>.Failure(refused);
                plan = Pause(targets);
            }

            Decide(plan);
            var outcome = plan.Outcome();
            if (beforeWrite is not null)
                await beforeWrite(outcome);

            List<OffsetWrite> writes;
            lock (_lock)
                writes = [.. plan.Snapshots.Select(kv => new OffsetWrite(kv.Key, kv.Value, ++plan.States[kv.Key.PartitionId].Version))];
            if (alsoWrite is not null)
                writes.AddRange(alsoWrite(outcome));

            try
            {
                await Offsets.WriteAtomicallyAsync(writes, cancellationToken);
            }
            catch
            {
                lock (_lock)
                    Rebuild(plan, durable: true);
                throw;
            }

            lock (_lock)
                Rebuild(plan, durable: false);
            LogRewound(_logger, Name, outcome.Partitions.Count, outcome.Superseded.Count, outcome.Waiting.Count);
            return Crossdock.Contracts.Result<RewindOutcome, RewindRefused>.Success(outcome);
        }
        finally
        {
            _pump.Release();
            _rewinding.Release();
        }
    }

    /// <summary>Checks the targets against the group's partitions; null when the rewind can go ahead.</summary>
    private RewindRefused? Prepare(IReadOnlyList<RewindTarget> targets)
    {
        foreach (var target in targets)
        {
            if (!_partitions.TryGetValue(target.PartitionId, out var partition) || partition.Redrive is not null)
                return new RewindRefused(RewindFailure.UnknownPartition, $"Group '{Name}' does not read partition {target.PartitionId}.");
            if (partition.KeylessPending.Count > 0 || partition.Parks.Values.Any(p => p.IsOwn && p.State == ParkState.Pending))
                return new RewindRefused(RewindFailure.DeadLetterPending, $"Partition {target.PartitionId} has a dead letter not written yet; try again in a moment.");
            if (_dlqPartitions.TryGetValue(partition.Topic.Topic.Id, out var dlq) && dlq.Redrive!.Reletters.Count > 0)
                return new RewindRefused(RewindFailure.DeadLetterPending, $"The dead-letter queue of partition {target.PartitionId} has a letter not written yet; try again in a moment.");
        }

        return null;
    }

    /// <summary>Pauses every affected partition, revokes its leases, drops its read-ahead, and copies its state.</summary>
    private Plan Pause(IReadOnlyList<RewindTarget> targets)
    {
        var plan = new Plan();
        foreach (var target in targets)
            plan.Targets[target.PartitionId] = target;

        // A sealed target reset below its seal is no longer finished: its descendants wait for it again.
        foreach (var target in targets)
        {
            var partition = _partitions[target.PartitionId];
            if (partition.Info.Seal is { } seal && target.Offset < seal.EndOffset)
            {
                foreach (var descendant in Descendants(partition.Id))
                    plan.Waiting.Add(descendant);
            }
        }

        var affected = targets.Select(t => t.PartitionId).Concat(plan.Waiting).Distinct().ToList();
        foreach (var id in affected)
        {
            var partition = _partitions[id];
            plan.States[id] = partition;
            if (_dlqPartitions.TryGetValue(partition.Topic.Topic.Id, out var dlq) && !plan.States.ContainsKey(dlq.Id))
                plan.States[dlq.Id] = dlq;
        }

        foreach (var partition in plan.States.Values)
        {
            partition.Paused = true;
            DropDelivery(partition);
            plan.Old[partition.Id] = Capture(partition);
            plan.Logs[partition.Id] = partition.Redrive is null ? partition.Topic.Topic.Handle(partition.Id)?.Log : null;
        }

        return plan;
    }

    /// <summary>Every partition descended from <paramref name="id"/> (children of its split or merge, their children, ...).</summary>
    private HashSet<Guid> Descendants(Guid id)
    {
        var found = new HashSet<Guid>();
        var queue = new Queue<Guid>([id]);
        while (queue.Count > 0)
        {
            var parent = queue.Dequeue();
            foreach (var child in _partitions.Values.Where(p => p.Redrive is null && p.Info.Parents.Contains(parent)))
            {
                if (found.Add(child.Id))
                    queue.Enqueue(child.Id);
            }
        }

        return found;
    }

    /// <summary>Revokes the partition's leases (a later ack is refused as stale) and drops what it read ahead.</summary>
    private void DropDelivery(PartitionState partition)
    {
        foreach (var flight in partition.InFlight.Values)
        {
            flight.Member.InFlightCount--;
            flight.Key.Current = null;
        }

        partition.InFlight.Clear();
        LeaseRemoved();
        partition.Keys.Clear();
        foreach (var lane in partition.Ready)
            lane.Clear();
        Array.Clear(partition.BufferedByLane);
        partition.Delayed.Clear();
        partition.Buffered = 0;
        partition.Held = 0;
        partition.Incoming = null;
        partition.Redrive?.Taken.Clear();
        if (partition.Redrive is { } redrive)
            redrive.Cursor = 0;
    }

    /// <summary>Decides every new snapshot from the copies (outside the lock: it reads the logs).</summary>
    private void Decide(Plan plan)
    {
        foreach (var (id, target) in plan.Targets)
        {
            var old = plan.Old[id];
            var oldAcks = new AckState(old);
            var acks = new AckState(target.Offset);
            var stragglers = 0;
            if (target.FromTimestampMs is { } from && plan.Logs[id] is { } log)
                stragglers = SkipStragglers(log, target.Offset, from, oldAcks, acks);

            // Parks: an own park whose message is delivered again is lifted (its letter is superseded); one whose message
            // stays processed is kept. A park carried over from a partition this rewind resets is dropped: it is carried
            // over again, if it still applies, when that partition is finished.
            var parks = old.Parks.Where(p => p.IsOwn ? acks.IsAcked(p.ParkedOffset) : !plan.Targets.ContainsKey(p.Origin!.Value)).ToList();
            var cleared = old.Parks.Count - parks.Count;
            plan.Snapshots[new OffsetKey(Id, id)] = new OffsetSnapshot(acks.Committed, NowMs(), [.. acks.Ranges]) { Parks = parks };
            plan.Rewound.Add(new PartitionRewound(id, old.Committed, target.Offset, target.FromTimestampMs, stragglers, old.Retries.Count, cleared));
            plan.NewAcks[id] = acks;
        }

        foreach (var id in plan.Waiting.Where(w => !plan.Targets.ContainsKey(w)))
        {
            var old = plan.Old[id];
            plan.Snapshots[new OffsetKey(Id, id)] = old with { Parks = [.. old.Parks.Where(p => p.IsOwn || !plan.Targets.ContainsKey(p.Origin!.Value))] };
        }

        // Open dead letters whose source message is delivered again are resolved as superseded.
        foreach (var dlq in plan.States.Values.Where(p => p.Redrive is not null))
        {
            var old = plan.Old[dlq.Id];
            var resolved = new AckState(old);
            var eligible = old.Eligible.ToList();
            foreach (var record in DeadLetterQueues.Read(dlq.Redrive!.Dlq))
            {
                if (resolved.IsAcked(record.Offset))
                    continue;
                var letter = DeadLetterFormat.Decode(record);
                var h = letter.Headers;
                if (!plan.NewAcks.TryGetValue(h.SourcePartitionId, out var acks) || acks.IsAcked(h.SourceOffset))
                    continue;
                resolved.Ack(record.Offset);
                eligible = Unmark(eligible, record.Offset);
                plan.Superseded.Add(new SupersededLetter(dlq.Redrive.SourceTopicId, h.Id, record.Offset, h.SourcePartitionId, h.SourceOffset));
            }

            plan.Snapshots[new OffsetKey(Id, dlq.Id, OffsetRecord.RedriveStateType)] =
                new OffsetSnapshot(resolved.Committed, NowMs(), [.. resolved.Ranges]) { Eligible = eligible, Retries = [.. old.Retries.Where(r => !resolved.IsAcked(r.Offset))] };
        }
    }

    /// <summary>
    /// Marks acked, in the new state, the messages from <paramref name="start"/> on that are stamped before
    /// <paramref name="fromMs"/> and were processed already: a rewind to a time delivers again exactly the messages stamped at
    /// or after it. Messages not processed yet are left to be delivered. Returns how many were skipped.
    /// </summary>
    private static int SkipStragglers(PartitionLog log, long start, long fromMs, AckState oldAcks, AckState acks)
    {
        var high = oldAcks.Ranges.Count > 0 ? oldAcks.Ranges[^1].End : oldAcks.Committed;
        var skipped = 0;
        var offset = start;
        try
        {
            while (offset < high)
            {
                var read = log.Read(offset, MaxReadBytes);
                if (read.IsFailure)
                    break;
                foreach (var record in read.Value.Records)
                {
                    if (record.Offset < offset || record.Offset >= high)
                        continue;
                    if (record.Timestamp < fromMs && oldAcks.IsAcked(record.Offset))
                    {
                        acks.Ack(record.Offset);
                        skipped++;
                    }
                }

                if (read.Value.NextOffset <= offset)
                    break;
                offset = read.Value.NextOffset;
            }
        }
        catch (ObjectDisposedException)
        {
            // retired meanwhile: nothing more to skip
        }

        return skipped;
    }

    private static List<EligibleRange> Unmark(List<EligibleRange> eligible, long offset)
    {
        var result = new List<EligibleRange>(eligible.Count + 1);
        foreach (var range in eligible)
        {
            if (offset < range.Start || offset >= range.End)
            {
                result.Add(range);
                continue;
            }

            if (range.Start < offset)
                result.Add(range with { End = offset });
            if (offset + 1 < range.End)
                result.Add(range with { Start = offset + 1 });
        }

        return result;
    }

    /// <summary>
    /// Rebuilds every paused partition from its new snapshot (or, when the write failed, from the last one appended), as a
    /// restart would, keeps its owner, and resumes it. Descendants waiting for a reset parent lose their owner until it is
    /// finished; the reset parent is assigned again by the rebalance that follows.
    /// </summary>
    private void Rebuild(Plan plan, bool durable)
    {
        foreach (var (id, old) in plan.States)
        {
            if (!_topics.ContainsKey(old.Redrive?.SourceTopicId ?? old.Topic.Topic.Id) && !_partitions.ContainsKey(id))
                continue; // the group stopped reading the topic meanwhile
            var key = new OffsetKey(Id, id, old.RecordType);
            var snapshot = durable ? Offsets.Get(key) : plan.Snapshots.GetValueOrDefault(key) ?? Offsets.Get(key);
            PartitionState rebuilt;
            if (old.Redrive is { } redrive)
            {
                var state = new RedriveState(redrive.Dlq) { Source = redrive.Source };
                rebuilt = new PartitionState(old.Info, old.Topic, snapshot is null ? new AckState(0) : new AckState(snapshot), 0) { Redrive = state };
                if (snapshot is not null)
                {
                    foreach (var retry in snapshot.Retries)
                        rebuilt.Retries[retry.Offset] = retry.FailedAttempts;
                    state.Eligible.AddRange(snapshot.Eligible);
                    state.Reletters.AddRange(snapshot.Reletters.Select(r => new Reletter(r.OldOffset, r.NewId, r.DlqLogEnd, r.Cause, r.RedriveActionId)));
                }

                _dlqPartitions[redrive.SourceTopicId] = rebuilt;
            }
            else
            {
                var acks = snapshot is null ? new AckState(0) : new AckState(snapshot);
                acks.AdvanceTo(LogStart(plan.Logs[id]));
                rebuilt = new PartitionState(old.Info, old.Topic, acks, acks.Committed);
                if (snapshot is not null)
                    Restore(rebuilt, snapshot);
            }

            rebuilt.Owner = old.Owner;
            rebuilt.LastOwner = old.LastOwner;
            rebuilt.Version = old.Version;
            rebuilt.Finished = old.Finished && IsFinished(rebuilt);
            if (!durable && plan.Waiting.Contains(id))
            {
                rebuilt.LastOwner = old.Owner ?? old.LastOwner;
                rebuilt.Owner = null;
            }

            _partitions[id] = rebuilt;
        }

        Rebalance(balance: false, NowMs(), durable ? "a rewind failed and was undone" : "a rewind reset partitions");
    }

    private static Crossdock.Contracts.Result<RewindOutcome, RewindRefused> Refuse(RewindFailure code, string message) =>
        Crossdock.Contracts.Result<RewindOutcome, RewindRefused>.Failure(new RewindRefused(code, message));

    /// <summary>A rewind being decided: the targets, the paused partitions and their old state, and the new snapshots.</summary>
    private sealed class Plan
    {
        public Dictionary<Guid, RewindTarget> Targets { get; } = [];
        public HashSet<Guid> Waiting { get; } = [];
        public Dictionary<Guid, PartitionState> States { get; } = [];
        public Dictionary<Guid, OffsetSnapshot> Old { get; } = [];
        public Dictionary<Guid, PartitionLog?> Logs { get; } = [];
        public Dictionary<Guid, AckState> NewAcks { get; } = [];
        public Dictionary<OffsetKey, OffsetSnapshot> Snapshots { get; } = [];
        public List<PartitionRewound> Rewound { get; } = [];
        public List<SupersededLetter> Superseded { get; } = [];

        public RewindOutcome Outcome() => new([.. Rewound], [.. Superseded], [.. Waiting.Where(w => !Targets.ContainsKey(w)).Order()]);
    }

    [LoggerMessage(Level = LogLevel.Information, Message = "Group {Group}: rewound {Partitions} partitions; {Superseded} dead letters superseded; {Waiting} descendant partitions wait for a reset parent.")]
    private static partial void LogRewound(ILogger logger, string group, int partitions, int superseded, int waiting);
}
