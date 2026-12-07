using System.Text;
using Crossdock.Messaging.Broker;
using Crossdock.Messaging.Exchanges.StoreOnce;
using Crossdock.Messaging.Groups.DeadLetters;
using Crossdock.Messaging.Groups.Offsets;
using Crossdock.Messaging.Groups.Retries;
using Crossdock.Messaging.Storage;
using Crossdock.Messaging.Topics;
using Microsoft.Extensions.Logging;

namespace Crossdock.Messaging.Groups;

/// <summary>
/// Parked keys, dead letters and redrive (MSG 5).
/// </summary>
/// <remarks>
/// <para>
/// <b>Giving up, crash-safe.</b> A message given up on is parked as pending, with a new dead-letter id. Then, outside the
/// lock: the DLQ's log end is saved with the pending park; the letter is appended (fsynced); the DEAD_LETTERED action is
/// recorded; the park becomes dead-lettered and the source offset is acked, in one snapshot. After a crash at any point the
/// pending park is found in <c>__consumer_offsets</c>, the letter is searched for by its id from the saved log end, and the
/// remaining steps run: never a second copy, never a lost one.
/// </para>
/// <para>
/// <b>Redrive.</b> A subscription's DLQ belongs to this group alone, so a redrive marks the chosen letters eligible in the
/// DLQ partition's state (record type 2) and the group delivers them from there, in DLQ order per key: no other group sees
/// them. A redriven letter's ack resolves it (type 2 written first), then resumes the key parked on it (type 1). A redriven
/// letter that fails its attempts again goes back to the DLQ as a new letter (attempts counted afresh), the park follows it,
/// and the old letter is resolved.
/// </para>
/// </remarks>
internal sealed partial class GroupRuntime
{
    private readonly SemaphoreSlim _pump = new(1, 1);
    private readonly Dictionary<Guid, PartitionState> _dlqPartitions = [];

    /// <summary>The keys parked or held now: own parks (with their letter) and parks carried over a split or merge.</summary>
    public IReadOnlyList<ParkedKey> Parked
    {
        get
        {
            lock (_lock)
            {
                return [.. _partitions.Values.Where(p => p.Redrive is null)
                    .SelectMany(p => p.Parks.Values.Concat(p.KeylessPending).Select(k => new ParkedKey(
                        p.Id, k.Key, k.Origin, k.ParkedOffset, k.State, k.DeadLetterId, k.Cause, p.Held)))
                    .OrderBy(k => k.PartitionId).ThenBy(k => k.Offset)];
            }
        }
    }

    /// <summary>How many held messages of parked keys the partition skipped so far (they count as lag but not as lag growth).</summary>
    public int Held(Guid partitionId)
    {
        lock (_lock)
            return _partitions.TryGetValue(partitionId, out var partition) ? partition.Held : 0;
    }

    /// <summary>True when the group reads the topic now.</summary>
    public bool Reads(Guid topicId)
    {
        lock (_lock)
            return _topics.ContainsKey(topicId);
    }

    /// <summary>Opens the state of one of the group's dead-letter queues (with its saved redrive progress), once.</summary>
    public void AttachDlq(DlqHandle dlq)
    {
        lock (_lock)
        {
            if (_dlqPartitions.ContainsKey(dlq.SourceTopicId))
                return;
            var info = dlq.Topic.Layout.Partitions[0];
            var snapshot = Offsets.Get(new OffsetKey(Id, info.Id, OffsetRecord.RedriveStateType));
            var source = _topics.GetValueOrDefault(dlq.SourceTopicId);
            var redrive = new RedriveState(dlq) { Source = source };
            var partition = new PartitionState(info, source ?? new SubscribedTopic(dlq.Topic, null, RetryPolicy.Default), snapshot is null ? new AckState(0) : new AckState(snapshot), 0)
            {
                Redrive = redrive,
                Version = Offsets.VersionOf(new OffsetKey(Id, info.Id, OffsetRecord.RedriveStateType)),
            };
            if (snapshot is not null)
            {
                foreach (var retry in snapshot.Retries)
                    partition.Retries[retry.Offset] = retry.FailedAttempts;
                redrive.Eligible.AddRange(snapshot.Eligible);
                redrive.Reletters.AddRange(snapshot.Reletters.Select(r => new Reletter(r.OldOffset, r.NewId, r.DlqLogEnd, r.Cause, r.RedriveActionId)));
            }

            _partitions[info.Id] = partition;
            _dlqPartitions[dlq.SourceTopicId] = partition;
        }
    }

    // ---- Parks ----

    /// <summary>
    /// Gives up on a message. From a source partition: it is parked as pending (its key's buffered messages become held), to
    /// be dead-lettered by <see cref="PumpDeadLettersAsync"/>. From a DLQ partition (a redrive): it goes back to the DLQ as a
    /// new letter.
    /// </summary>
    private void GiveUp(PartitionState partition, InFlight flight, StoredCause cause)
    {
        var offset = flight.Record.Offset;
        partition.InFlight.Remove(offset);
        flight.Member.InFlightCount--;
        LeaseRemoved();
        var queue = flight.Key;
        queue.Current = null;
        partition.Retries.Remove(offset);
        partition.Dirty = true;

        if (partition.Redrive is { } redrive)
        {
            var reletter = new Reletter(offset, BrokerIds.New(Time), LogEndOrUnknown(redrive.Dlq), cause, redrive.ActionOf(offset)) { Record = flight.Record };
            redrive.Reletters.Add(reletter);
            MakeReady(partition, queue, front: false);
            Forget(partition, queue);
            LogRelettered(_logger, Name, offset, cause.Attempts, cause.Kind);
            return;
        }

        // The DLQ's log end now, when the DLQ exists: saved with the pending park, so the letter is searched for from there.
        var logEnd = _dlqPartitions.TryGetValue(partition.Topic.Topic.Id, out var dlqPartition) ? LogEndOrUnknown(dlqPartition.Redrive!.Dlq) : -1;
        var park = new Park(flight.Record.Key, null, offset, ParkState.Pending, BrokerIds.New(Time), logEnd, cause) { Record = flight.Record };
        if (flight.Record.Key is { } key)
        {
            partition.Parks[key] = park;
            HoldBuffered(partition, queue);
        }
        else
        {
            partition.KeylessPending.Add(park);
        }

        LogParked(_logger, Name, partition.Id, offset, cause.Attempts, cause.Kind);
    }

    private static long LogEndOrUnknown(DlqHandle dlq)
    {
        try
        {
            return dlq.Log.LogEndOffset;
        }
        catch (Exception e) when (e is ObjectDisposedException or InvalidOperationException)
        {
            return -1;
        }
    }

    /// <summary>The key's buffered messages become held: left in the log, read again when the key resumes.</summary>
    private static void HoldBuffered(PartitionState partition, KeyQueue queue)
    {
        var count = queue.Messages.Count;
        foreach (var pending in queue.Messages)
            AddBuffered(partition, pending.Lane, -1);
        partition.Held += count;
        queue.Messages.Clear();
        if (queue.ReadyNode is { List: { } list } node)
        {
            list.Remove(node);
            queue.ReadyNode = null;
        }

        if (queue.IsDelayed)
        {
            partition.Delayed.Remove(queue);
            queue.IsDelayed = false;
        }

        if (queue.Key is not null && queue.Current is null)
            partition.Keys.Remove(queue.Key);
    }

    /// <summary>True for a record not to deliver now: a held message of a parked key, or a message given up on whose letter is pending.</summary>
    private static bool IsHeld(PartitionState partition, LogRecord record)
    {
        if (record.Key is { } key)
        {
            if (!partition.Parks.TryGetValue(key, out var park))
                return IsPendingLetter(partition, record);
            if (!(park.IsOwn && park.ParkedOffset == record.Offset))
                partition.Held++;
            return true;
        }

        return IsPendingLetter(partition, record);
    }

    /// <summary>A message given up on that holds nothing (keyless, or expired: MSG 7) whose letter is still pending.</summary>
    private static bool IsPendingLetter(PartitionState partition, LogRecord record) =>
        partition.KeylessPending.Count > 0 && partition.KeylessPending.Any(k => k.ParkedOffset == record.Offset);

    /// <summary>
    /// Lifts a key's park in a partition: its held messages are read again from the log, in order, and delivered before its
    /// later ones.
    /// </summary>
    private void Resume(PartitionState partition, byte[] key, string why)
    {
        partition.Parks.Remove(key);
        partition.Dirty = true;
        var found = 0;
        var log = partition.Topic.Topic.Handle(partition.Id)?.Log;
        if (log is not null)
        {
            try
            {
                var offset = partition.Acks.Committed;
                while (offset < partition.Fetch)
                {
                    var read = log.Read(offset, MaxReadBytes);
                    if (read.IsFailure)
                    {
                        if (read.Error.LogStartOffset > offset)
                        {
                            offset = read.Error.LogStartOffset;
                            continue;
                        }

                        break;
                    }

                    foreach (var record in read.Value.Records)
                    {
                        if (record.Offset < offset || record.Offset >= partition.Fetch || record.IsReserved || partition.Acks.IsAcked(record.Offset)
                            || IsPendingLetter(partition, record))
                            continue;
                        if (record.Key is { } k && k.AsSpan().SequenceEqual(key))
                        {
                            Enqueue(partition, record);
                            found++;
                        }
                    }

                    var next = read.Value.NextOffset;
                    if (next <= offset)
                        break;
                    offset = next;
                }
            }
            catch (ObjectDisposedException)
            {
                // retired meanwhile
            }
        }

        partition.Held = partition.Parks.Count == 0 ? 0 : Math.Max(0, partition.Held - found);
        LogResumed(_logger, Name, partition.Id, Encoding.UTF8.GetString(key), found, why);
    }

    /// <summary>Resumes the key parked on the letter in its source partition (a redriven letter was processed); returns that partition.</summary>
    private PartitionState? ResumeParkedOn(Guid sourceTopicId, Guid sourcePartitionId, byte[]? key, Guid deadLetterId)
    {
        if (key is null || !_partitions.TryGetValue(sourcePartitionId, out var source) || source.Redrive is not null || source.Topic.Topic.Id != sourceTopicId)
            return null;
        if (!source.Parks.TryGetValue(key, out var park) || !park.IsOwn || park.DeadLetterId != deadLetterId)
            return null;
        Resume(source, key, "its redriven dead letter was processed");
        return source;
    }

    /// <summary>
    /// Every pass: lifts carried-over parks whose key is done in the origin partition, resumes keys whose letter was resolved
    /// by a redrive (a crash between its two writes), and warns when retention deleted held messages.
    /// </summary>
    private void MaintainParks()
    {
        foreach (var partition in _partitions.Values)
        {
            if (partition.Redrive is not null || partition.Parks.Count == 0 || partition.Paused)
                continue;
            foreach (var park in partition.Parks.Values.ToList())
            {
                if (park.Origin is { } origin)
                {
                    if (KeyDoneIn(origin, park.Key!))
                        Resume(partition, park.Key!, "it is done in the partition its park came from");
                }
                else if (park.State == ParkState.DeadLettered && _dlqPartitions.TryGetValue(partition.Topic.Topic.Id, out var dlq)
                         && dlq.Acks.IsAcked(park.DlqPosition) && !dlq.Redrive!.Reletters.Any(r => r.OldOffset == park.DlqPosition))
                {
                    Resume(partition, park.Key!, "its dead letter was resolved by a redrive");
                }
            }

            var start = LogStart(partition.Topic.Topic.Handle(partition.Id)?.Log);
            if (partition.Parks.Count > 0 && start > partition.Acks.Committed)
            {
                LogHeldDeleted(_logger, Name, partition.Id, partition.Acks.Committed, start);
                partition.Acks.AdvanceTo(start);
                partition.Dirty = true;
            }
        }
    }

    /// <summary>True when the key has nothing left in the origin partition: no park, nothing buffered or leased, everything read.</summary>
    private bool KeyDoneIn(Guid originId, byte[] key)
    {
        if (!_partitions.TryGetValue(originId, out var origin) || origin.Finished || IsFinished(origin))
            return true;
        if (origin.Parks.ContainsKey(key) || origin.Keys.ContainsKey(key))
            return false;
        return origin.Info.Seal is not { } seal || origin.Fetch >= seal.EndOffset;
    }

    /// <summary>
    /// A sealed partition acked up to its seal except the held messages of its parked keys (each parked key dead-lettered):
    /// its children can be assigned, and its parks are carried over to them.
    /// </summary>
    private static bool IsDrained(PartitionState partition) =>
        partition.Redrive is null
        && partition.Info.Seal is { } seal
        && !partition.Finished
        && partition.Parks.Count > 0
        && partition.Fetch >= seal.EndOffset
        && partition.Buffered == 0
        && partition.InFlight.Count == 0
        && partition.Delayed.Count == 0
        && partition.KeylessPending.Count == 0
        && partition.Parks.Values.All(p => !p.IsOwn || p.State == ParkState.DeadLettered);

    /// <summary>Gives the partition a carried-over park for each key parked in a drained parent that hashes into its range.</summary>
    private void CarryParksOver(PartitionState child)
    {
        foreach (var parentId in child.Info.Parents)
        {
            if (!_partitions.TryGetValue(parentId, out var parent) || parent.Finished || IsFinished(parent))
                continue;
            foreach (var key in parent.Parks.Keys)
            {
                if (child.Parks.ContainsKey(key) || !child.Info.Range.Contains(KeyHash.Of(key)))
                    continue;
                child.Parks[key] = Park.Inherited(key, parent.Id);
                child.Dirty = true;
                if (child.Keys.TryGetValue(key, out var queue))
                    HoldBuffered(child, queue);
                LogCarried(_logger, Name, Encoding.UTF8.GetString(key), parent.Id, child.Id);
            }
        }
    }

    /// <summary>Loads a source partition's saved retries and parks.</summary>
    private static void Restore(PartitionState partition, OffsetSnapshot snapshot)
    {
        foreach (var retry in snapshot.Retries)
            partition.Retries[retry.Offset] = retry.FailedAttempts;
        foreach (var entry in snapshot.Parks)
        {
            var park = new Park(entry.Key, entry.Origin, entry.ParkedOffset, entry.State, entry.DeadLetterId, entry.DlqPosition, entry.Cause);
            if (entry.Key is { } key && entry.Cause?.Kind != FailureKind.Expired) // an expired message parks nothing (MSG 7)
                partition.Parks[key] = park;
            else
                partition.KeylessPending.Add(park);
        }
    }

    /// <summary>The partition's snapshot to append now, with a new version.</summary>
    private Write Snapshot(PartitionState partition)
    {
        partition.Dirty = false;
        return new Write(new OffsetKey(Id, partition.Id, partition.RecordType), Capture(partition), ++partition.Version);
    }

    /// <summary>The partition's state as a snapshot, changing nothing.</summary>
    private OffsetSnapshot Capture(PartitionState partition)
    {
        var acks = partition.Acks;
        var retries = partition.Retries
            .Where(kv => kv.Key >= acks.Committed && !acks.IsAcked(kv.Key))
            .OrderBy(kv => kv.Key)
            .Select(kv => new RetryEntry(kv.Key, kv.Value))
            .ToList();
        var snapshot = new OffsetSnapshot(acks.Committed, NowMs(), [.. acks.Ranges]) { Retries = retries };
        if (partition.Redrive is { } redrive)
        {
            snapshot = snapshot with
            {
                Eligible = [.. redrive.Eligible],
                Reletters = [.. redrive.Reletters.Select(r => new ReletterEntry(r.OldOffset, r.NewId, r.DlqLogEnd, r.Cause, r.RedriveActionId))],
            };
        }
        else
        {
            snapshot = snapshot with { Parks = [.. partition.Parks.Values.Concat(partition.KeylessPending).Select(p => p.ToEntry())] };
        }

        return snapshot;
    }

    private static string? Truncate(string? detail)
    {
        if (detail is null || Encoding.UTF8.GetByteCount(detail) <= DeadLetterLimits.MaxReasonDetailBytes)
            return detail;
        var length = detail.Length;
        while (length > 0 && Encoding.UTF8.GetByteCount(detail.AsSpan(0, length)) > DeadLetterLimits.MaxReasonDetailBytes)
            length--;
        if (length > 0 && char.IsHighSurrogate(detail[length - 1]))
            length--;
        return detail[..length];
    }

    // ---- Redrive delivery ----

    /// <summary>Reads the eligible letters of a DLQ partition into its key queues (keyed by the original key), in DLQ order.</summary>
    private void FillRedrive(PartitionState partition)
    {
        var redrive = partition.Redrive!;
        var log = redrive.Dlq.Topic.Handle(partition.Id)?.Log;
        if (log is null)
            return;
        try
        {
            foreach (var range in redrive.Eligible.ToList())
            {
                if (partition.Buffered >= ReadAheadPerPartition)
                    break;
                if (range.End <= redrive.Cursor)
                    continue;
                var offset = Math.Max(range.Start, redrive.Cursor);
                while (offset < range.End && partition.Buffered < ReadAheadPerPartition)
                {
                    var read = log.Read(offset, MaxReadBytes);
                    if (read.IsFailure)
                        return;
                    foreach (var record in read.Value.Records)
                    {
                        if (record.Offset < offset)
                            continue;
                        if (record.Offset >= range.End)
                            break;
                        if (!partition.Acks.IsAcked(record.Offset) && redrive.Taken.Add(record.Offset))
                            Enqueue(partition, record);
                        offset = record.Offset + 1;
                    }

                    var next = Math.Min(read.Value.NextOffset, range.End);
                    if (next <= offset && offset < range.End)
                        break;
                    offset = Math.Max(offset, next);
                }

                redrive.Cursor = offset;
            }
        }
        catch (ObjectDisposedException)
        {
            // the DLQ was deleted meanwhile (its group is being deleted)
        }
    }

    /// <summary>A DLQ partition whose source the group no longer reads stops being delivered.</summary>
    private static void UnassignRedrive(PartitionState partition)
    {
        if (partition.InFlight.Count == 0)
        {
            partition.Owner = null;
            partition.Incoming = null;
        }
    }

    // ---- The dead-letter pump ----

    /// <summary>
    /// Writes every pending dead letter (parks and redriven letters that failed again) to its DLQ, one at a time, in the
    /// crash-safe order. Run after a nack gives up (before it returns), on every coordinator tick, and when the group starts.
    /// </summary>
    public async Task PumpDeadLettersAsync(CancellationToken cancellationToken = default)
    {
        await _pump.WaitAsync(cancellationToken);
        try
        {
            while (true)
            {
                Work? work;
                lock (_lock)
                    work = NextWork();
                switch (work)
                {
                    case null:
                        return;
                    case ParkWork park:
                        await ProcessAsync(park, cancellationToken);
                        break;
                    case ReletterWork reletter:
                        await ProcessAsync(reletter, cancellationToken);
                        break;
                }
            }
        }
        finally
        {
            _pump.Release();
        }
    }

    /// <summary>True when a dead letter waits to be written.</summary>
    public bool HasPendingDeadLetters
    {
        get
        {
            lock (_lock)
                return NextWork() is not null;
        }
    }

    private Work? NextWork()
    {
        foreach (var partition in _partitions.Values)
        {
            if (partition.Redrive is { } redrive)
            {
                if (redrive.Reletters.FirstOrDefault() is { } r)
                    return new ReletterWork(redrive.SourceTopicId, r.OldOffset, r.NewId, r.DlqLogEnd, r.Cause, r.RedriveActionId, r.Record);
                continue;
            }

            var park = partition.Parks.Values.FirstOrDefault(p => p.IsOwn && p.State == ParkState.Pending) ?? partition.KeylessPending.FirstOrDefault();
            if (park is not null)
            {
                return new ParkWork(
                    partition.Id, partition.Topic.Topic.Id, partition.Topic.Topic.Name, partition.Topic.Queue is not null, park.Key, park.ParkedOffset,
                    park.DeadLetterId, park.DlqPosition, park.Cause!, park.Record, partition.Topic.Topic.Handle(partition.Id)?.Log);
            }
        }

        return null;
    }

    private async Task<DlqHandle> DlqAsync(Guid sourceTopicId, string sourceTopicName, CancellationToken cancellationToken)
    {
        lock (_lock)
        {
            if (_dlqPartitions.TryGetValue(sourceTopicId, out var known))
                return known.Redrive!.Dlq;
        }

        var dlq = await _services.DeadLetters.GetOrCreateAsync(Id, Name, sourceTopicId, sourceTopicName, cancellationToken);
        AttachDlq(dlq);
        return dlq;
    }

    private async Task ProcessAsync(ParkWork work, CancellationToken cancellationToken)
    {
        var dlq = await DlqAsync(work.SourceTopicId, work.SourceTopicName, cancellationToken);
        var logEnd = work.DlqPosition;
        if (logEnd < 0)
        {
            logEnd = dlq.Log.LogEndOffset;
            Write? saved;
            lock (_lock)
            {
                saved = FindPark(work) is { } found ? Mark(found.Partition, found.Park, logEnd) : null;
            }

            if (saved is { } s)
                await WriteInOrderAsync([s], cancellationToken);
        }

        var offset = DeadLetterQueues.FindById(dlq, work.DeadLetterId, logEnd);
        if (offset is null)
        {
            var original = work.Record ?? (work.SourceLog is { } log ? ReadAtOrNull(log, work.ParkedOffset) : null);
            if (original is null)
            {
                Write? dropped;
                lock (_lock)
                    dropped = DropPark(work);
                if (dropped is { } d)
                    await WriteInOrderAsync([d], cancellationToken);
                return;
            }

            var message = original;
            string? routingKey = null;
            if (work.IsQueue && original.IsPointer && original.Value is { } pointer)
                (message, routingKey) = _services.Exchanges.Resolve(PointerRecord.Decode(pointer));
            else if (work.IsQueue)
                routingKey = "";
            var headers = new DeadLetterHeaders(
                work.DeadLetterId, work.Cause.Kind, work.Cause.Detail, work.Cause.Attempts, Id, work.SourceTopicId, work.PartitionId, work.ParkedOffset,
                message.Timestamp, routingKey, null);
            offset = await DeadLetterQueues.AppendAsync(dlq, DeadLetterFormat.Build(message, headers, work.Cause.AtMs), cancellationToken);
        }

        var letter = DeadLetterFormat.Decode(DeadLetterQueues.ReadAt(dlq.Log, offset.Value)
            ?? throw new InvalidOperationException($"Dead letter {work.DeadLetterId} is not at offset {offset} of {dlq.Topic.Name}."));
        await _services.Audit.DeadLetteredAsync(Id, dlq.PartitionId, letter, cancellationToken);
        if (work.Cause.Kind != FailureKind.Expired && !_isShadow)
        {
            // MSG 8: a request given up on gets an error reply, so its caller learns now rather than at its timeout. (A request
            // that expired needs none: its caller timed out at the same instant. A shadow group never replies to a caller: its
            // dead letters stay in its own queue.) A crash before this line sends it after the restart, and a second one is
            // recorded as a duplicate.
            await _services.Requests.DeadLetteredAsync(
                letter.Original, $"Given up after {work.Cause.Attempts} attempts ({work.Cause.Kind}){(work.Cause.Detail is { } detail ? ": " + detail : "")}.", cancellationToken);
        }

        Write? done;
        lock (_lock)
        {
            done = null;
            if (FindPark(work) is { } found)
            {
                var (partition, park) = found;
                park.State = ParkState.DeadLettered;
                park.DlqPosition = offset.Value;
                park.Record = null;
                partition.Acks.Ack(park.ParkedOffset);
                partition.KeylessPending.Remove(park); // a keyless or expired letter holds nothing once it is written
                LogDeadLettered(_logger, Name, partition.Id, park.ParkedOffset, dlq.Topic.Name, offset.Value, park.Cause!.Attempts);
                done = Snapshot(partition);
            }
        }

        if (done is { } w)
            await WriteInOrderAsync([w], cancellationToken);
    }

    private async Task ProcessAsync(ReletterWork work, CancellationToken cancellationToken)
    {
        DlqHandle dlq;
        lock (_lock)
            dlq = _dlqPartitions[work.SourceTopicId].Redrive!.Dlq;
        var logEnd = work.DlqLogEnd;
        if (logEnd < 0)
        {
            logEnd = dlq.Log.LogEndOffset;
            Write saved;
            lock (_lock)
            {
                var partition = _dlqPartitions[work.SourceTopicId];
                partition.Redrive!.Reletters.First(r => r.NewId == work.NewId).DlqLogEnd = logEnd;
                saved = Snapshot(partition);
            }

            await WriteInOrderAsync([saved], cancellationToken);
        }

        var offset = DeadLetterQueues.FindById(dlq, work.NewId, logEnd);
        if (offset is null)
        {
            var old = DeadLetterFormat.Decode(work.Record ?? DeadLetterQueues.ReadAt(dlq.Log, work.OldOffset)
                ?? throw new InvalidOperationException($"Dead letter at offset {work.OldOffset} of {dlq.Topic.Name} is gone."));
            var headers = old.Headers with
            {
                Id = work.NewId,
                Reason = work.Cause.Kind,
                Detail = work.Cause.Detail,
                Attempts = work.Cause.Attempts,
                RedriveActionId = work.RedriveActionId,
            };
            offset = await DeadLetterQueues.AppendAsync(dlq, DeadLetterFormat.Build(old.Original, headers, work.Cause.AtMs), cancellationToken);
        }

        var letter = DeadLetterFormat.Decode(DeadLetterQueues.ReadAt(dlq.Log, offset.Value)
            ?? throw new InvalidOperationException($"Dead letter {work.NewId} is not at offset {offset} of {dlq.Topic.Name}."));
        await _services.Audit.DeadLetteredAsync(Id, dlq.PartitionId, letter, cancellationToken);

        // The park follows the new letter first; then the old letter is resolved (see MaintainParks for why this order).
        Write? source = null;
        Write dlqWrite;
        lock (_lock)
        {
            if (_partitions.TryGetValue(letter.Headers.SourcePartitionId, out var sourcePartition) && sourcePartition.Redrive is null
                && letter.Original.Key is { } key && sourcePartition.Parks.TryGetValue(key, out var park)
                && park.IsOwn && park.State == ParkState.DeadLettered && park.DlqPosition == work.OldOffset)
            {
                park.DeadLetterId = work.NewId;
                park.DlqPosition = offset.Value;
                park.Cause = work.Cause;
                source = Snapshot(sourcePartition);
            }

            var partition = _dlqPartitions[work.SourceTopicId];
            partition.Acks.Ack(work.OldOffset);
            partition.Redrive!.Resolve(work.OldOffset);
            partition.Redrive.Reletters.RemoveAll(r => r.NewId == work.NewId);
            LogDeadLettered(_logger, Name, letter.Headers.SourcePartitionId, letter.Headers.SourceOffset, dlq.Topic.Name, offset.Value, work.Cause.Attempts);
            dlqWrite = Snapshot(partition);
        }

        if (source is { } s)
            await Offsets.WriteAsync(s.Key, s.Snapshot, s.Version, cancellationToken);
        await Offsets.WriteAsync(dlqWrite.Key, dlqWrite.Snapshot, dlqWrite.Version, cancellationToken);
    }

    private (PartitionState Partition, Park Park)? FindPark(ParkWork work)
    {
        if (!_partitions.TryGetValue(work.PartitionId, out var partition))
            return null;
        var park = (work.Key is { } key ? partition.Parks.GetValueOrDefault(key) : null) is { } parked && parked.ParkedOffset == work.ParkedOffset
            ? parked
            : partition.KeylessPending.FirstOrDefault(p => p.ParkedOffset == work.ParkedOffset);
        return park is not null && park.IsOwn && park.DeadLetterId == work.DeadLetterId ? (partition, park) : null;
    }

    private Write Mark(PartitionState partition, Park park, long logEnd)
    {
        park.DlqPosition = logEnd;
        return Snapshot(partition);
    }

    /// <summary>The message given up on is gone from its source (retention deleted it before it was dead-lettered).</summary>
    private Write? DropPark(ParkWork work)
    {
        if (FindPark(work) is not var (partition, park))
            return null;
        LogLost(_logger, Name, partition.Id, park.ParkedOffset);
        if (park.Key is { } key && partition.Parks.TryGetValue(key, out var parked) && ReferenceEquals(parked, park))
            Resume(partition, key, "the message given up on was deleted by retention before it was dead-lettered");
        else
            partition.KeylessPending.Remove(park);
        return Snapshot(partition);
    }

    private static LogRecord? ReadAtOrNull(PartitionLog log, long offset)
    {
        try
        {
            return DeadLetterQueues.ReadAt(log, offset);
        }
        catch (ObjectDisposedException)
        {
            return null;
        }
    }

    // ---- For the dead-letter commands ----

    /// <summary>The state of the group's DLQ for a source topic, to tell each letter's status; null when it is not attached.</summary>
    public DlqView? View(Guid sourceTopicId)
    {
        lock (_lock)
        {
            if (!_dlqPartitions.TryGetValue(sourceTopicId, out var partition))
                return null;
            var parkedOn = _partitions.Values
                .Where(p => p.Redrive is null && p.Topic.Topic.Id == sourceTopicId)
                .SelectMany(p => p.Parks.Values.Where(k => k.IsOwn).Select(k => k.DeadLetterId))
                .ToHashSet();
            return new DlqView(
                partition.Acks.Snapshot(0),
                [.. partition.Redrive!.Eligible],
                [.. partition.Redrive.Reletters.Select(r => r.OldOffset)],
                parkedOn);
        }
    }

    /// <summary>Makes the letters at <paramref name="offsets"/> eligible for delivery again (those still open); returns the write.</summary>
    public Write MarkEligible(Guid sourceTopicId, IReadOnlyList<long> offsets, Guid redriveActionId)
    {
        lock (_lock)
        {
            var partition = _dlqPartitions[sourceTopicId];
            var redrive = partition.Redrive!;
            var open = offsets.Where(o => !partition.Acks.IsAcked(o) && !redrive.IsEligible(o)).Order().ToList();
            redrive.Add(open, redriveActionId);
            if (open.Count > 0)
                redrive.Cursor = Math.Min(redrive.Cursor, open[0]);
            LogRedriven(_logger, Name, redrive.Dlq.Topic.Name, open.Count, redriveActionId);
            return Snapshot(partition);
        }
    }

    /// <summary>The letter the key is parked on in the source topic: its partition and id, or why it cannot be released.</summary>
    public (Guid PartitionId, Guid DeadLetterId)? ParkedLetter(Guid sourceTopicId, byte[] key, out bool pending)
    {
        lock (_lock)
        {
            pending = false;
            foreach (var partition in _partitions.Values.Where(p => p.Redrive is null && p.Topic.Topic.Id == sourceTopicId))
            {
                if (partition.Parks.TryGetValue(key, out var park) && park.IsOwn)
                {
                    pending = park.State == ParkState.Pending;
                    return (partition.Id, park.DeadLetterId);
                }
            }

            return null;
        }
    }

    /// <summary>Releases the key parked on the letter: it resumes in order; the letter stays open. Null when it is no longer parked on it.</summary>
    public Write? ReleaseKey(Guid partitionId, byte[] key, Guid deadLetterId)
    {
        lock (_lock)
        {
            if (!_partitions.TryGetValue(partitionId, out var partition) || !partition.Parks.TryGetValue(key, out var park)
                || !park.IsOwn || park.DeadLetterId != deadLetterId || park.State != ParkState.DeadLettered)
            {
                return null;
            }

            Resume(partition, key, "an operator released it");
            return Snapshot(partition);
        }
    }

    /// <summary>Resolves an open letter without processing it.</summary>
    public Write Discard(Guid sourceTopicId, long dlqOffset)
    {
        lock (_lock)
        {
            var partition = _dlqPartitions[sourceTopicId];
            partition.Acks.Ack(dlqOffset);
            partition.Redrive!.Taken.Remove(dlqOffset);
            return Snapshot(partition);
        }
    }

    // ---- State ----

    /// <summary>A parked entry in memory (see <see cref="ParkEntry"/>); <see cref="Record"/> is the message, until it is dead-lettered.</summary>
    private sealed class Park(byte[]? key, Guid? origin, long parkedOffset, ParkState state, Guid deadLetterId, long dlqPosition, StoredCause? cause)
    {
        public byte[]? Key => key;
        public Guid? Origin => origin;
        public long ParkedOffset => parkedOffset;
        public ParkState State { get; set; } = state;
        public Guid DeadLetterId { get; set; } = deadLetterId;
        public long DlqPosition { get; set; } = dlqPosition;
        public StoredCause? Cause { get; set; } = cause;
        public LogRecord? Record { get; set; }
        public bool IsOwn => Origin is null;

        public static Park Inherited(byte[] key, Guid origin) => new(key, origin, -1, ParkState.DeadLettered, Guid.Empty, -1, null);

        public ParkEntry ToEntry() => new(Key, Origin, ParkedOffset, State, DeadLetterId, DlqPosition, Cause);
    }

    /// <summary>A redriven letter that failed again and goes back to the DLQ as <see cref="NewId"/>.</summary>
    private sealed class Reletter(long oldOffset, Guid newId, long dlqLogEnd, StoredCause cause, Guid redriveActionId)
    {
        public long OldOffset => oldOffset;
        public Guid NewId => newId;
        public long DlqLogEnd { get; set; } = dlqLogEnd;
        public StoredCause Cause => cause;
        public Guid RedriveActionId => redriveActionId;
        public LogRecord? Record { get; init; }
    }

    /// <summary>The redrive state of a DLQ partition: the letters to deliver again (with their redrive) and those going back.</summary>
    private sealed class RedriveState(DlqHandle dlq)
    {
        public DlqHandle Dlq => dlq;
        public Guid SourceTopicId => dlq.SourceTopicId;
        public SubscribedTopic? Source { get; set; }
        public List<EligibleRange> Eligible { get; } = [];
        public List<Reletter> Reletters { get; } = [];

        /// <summary>Every eligible offset below it has been read into the buffer.</summary>
        public long Cursor { get; set; }

        /// <summary>The eligible offsets read into the buffer (buffered, leased or going back), not resolved yet.</summary>
        public HashSet<long> Taken { get; } = [];

        public bool IsEligible(long offset) => Eligible.Any(r => r.Start <= offset && offset < r.End);

        public Guid ActionOf(long offset) => Eligible.FirstOrDefault(r => r.Start <= offset && offset < r.End).RedriveActionId;

        /// <summary>Adds sorted offsets, as ranges of consecutive offsets, all for one redrive.</summary>
        public void Add(IReadOnlyList<long> offsets, Guid actionId)
        {
            var i = 0;
            while (i < offsets.Count)
            {
                var start = offsets[i];
                var end = start + 1;
                while (i + 1 < offsets.Count && offsets[i + 1] == end)
                {
                    end++;
                    i++;
                }

                Eligible.Add(new EligibleRange(start, end, actionId));
                i++;
            }

            Eligible.Sort((a, b) => a.Start.CompareTo(b.Start));
        }

        /// <summary>A letter is resolved: it is no longer eligible.</summary>
        public void Resolve(long offset)
        {
            Taken.Remove(offset);
            var index = Eligible.FindIndex(r => r.Start <= offset && offset < r.End);
            if (index < 0)
                return;
            var range = Eligible[index];
            Eligible.RemoveAt(index);
            if (offset + 1 < range.End)
                Eligible.Insert(index, range with { Start = offset + 1 });
            if (range.Start < offset)
                Eligible.Insert(index, range with { End = offset });
        }
    }

    private abstract record Work;

    private sealed record ParkWork(
        Guid PartitionId, Guid SourceTopicId, string SourceTopicName, bool IsQueue, byte[]? Key, long ParkedOffset, Guid DeadLetterId, long DlqPosition,
        StoredCause Cause, LogRecord? Record, PartitionLog? SourceLog) : Work;

    private sealed record ReletterWork(Guid SourceTopicId, long OldOffset, Guid NewId, long DlqLogEnd, StoredCause Cause, Guid RedriveActionId, LogRecord? Record) : Work;

    [LoggerMessage(Level = LogLevel.Warning, Message = "Group {Group}: partition {PartitionId} offset {Offset} failed {Attempts} attempts (last: {Kind}); it is given up on and its key is parked.")]
    private static partial void LogParked(ILogger logger, string group, Guid partitionId, long offset, int attempts, FailureKind kind);

    [LoggerMessage(Level = LogLevel.Warning, Message = "Group {Group}: partition {PartitionId} offset {Offset} is dead-lettered to {Dlq} at offset {DlqOffset} after {Attempts} attempts.")]
    private static partial void LogDeadLettered(ILogger logger, string group, Guid partitionId, long offset, string dlq, long dlqOffset, int attempts);

    [LoggerMessage(Level = LogLevel.Warning, Message = "Group {Group}: the redriven dead letter at DLQ offset {Offset} failed {Attempts} attempts again (last: {Kind}); it goes back to the DLQ.")]
    private static partial void LogRelettered(ILogger logger, string group, long offset, int attempts, FailureKind kind);

    [LoggerMessage(Level = LogLevel.Information, Message = "Group {Group}: partition {PartitionId} key {Key} resumes with {Held} held messages: {Why}.")]
    private static partial void LogResumed(ILogger logger, string group, Guid partitionId, string key, int held, string why);

    [LoggerMessage(Level = LogLevel.Information, Message = "Group {Group}: the park of key {Key} is carried over from partition {Parent} to {Child}.")]
    private static partial void LogCarried(ILogger logger, string group, string key, Guid parent, Guid child);

    [LoggerMessage(Level = LogLevel.Information, Message = "Group {Group}: {Count} dead letters of {Dlq} are redriven (action {ActionId}).")]
    private static partial void LogRedriven(ILogger logger, string group, string dlq, int count, Guid actionId);

    [LoggerMessage(Level = LogLevel.Warning, Message = "Group {Group}: retention deleted held messages of parked keys in partition {PartitionId}, from offset {From} to {To}.")]
    private static partial void LogHeldDeleted(ILogger logger, string group, Guid partitionId, long from, long to);

    [LoggerMessage(Level = LogLevel.Warning, Message = "Group {Group}: partition {PartitionId} offset {Offset} was deleted by retention before it was dead-lettered.")]
    private static partial void LogLost(ILogger logger, string group, Guid partitionId, long offset);
}

/// <summary>A DLQ's state, copied for the commands: resolved offsets, eligible ranges, letters going back and letters keys are parked on.</summary>
internal sealed record DlqView(OffsetSnapshot Resolved, IReadOnlyList<EligibleRange> Eligible, IReadOnlyList<long> GoingBack, IReadOnlySet<Guid> ParkedOn)
{
    public DeadLetterStatus StatusOf(long offset)
    {
        if (offset < Resolved.Committed || Resolved.Acked.Any(r => r.Start <= offset && offset < r.End))
            return DeadLetterStatus.Resolved;
        return Eligible.Any(r => r.Start <= offset && offset < r.End) || GoingBack.Contains(offset) ? DeadLetterStatus.Redriving : DeadLetterStatus.Open;
    }
}
