using Crossdock.Contracts;
using Crossdock.Messaging.Broker;
using Crossdock.Messaging.Exchanges;
using Crossdock.Messaging.Exchanges.StoreOnce;
using Crossdock.Messaging.Groups.Offsets;
using Crossdock.Messaging.Storage;
using Crossdock.Messaging.Topics;
using Microsoft.Extensions.Logging;

namespace Crossdock.Messaging.Groups;

/// <summary>A topic a running group reads: its open log, and the queue's name when it is a queue's topic.</summary>
internal sealed record SubscribedTopic(TopicLog Topic, string? Queue);

/// <summary>
/// One consumer group as it runs in this process: its live members, which member owns which partition, and every
/// partition's delivery state (read-ahead buffer by key, leased messages, acks). Built when the first member joins and
/// rebuilt after a restart from <c>__consumer_offsets</c>; nothing here is stored except the acks.
/// </summary>
/// <remarks>
/// <para>
/// <b>Parallel by key.</b> Within a partition, every key has its own queue of messages. A key has at most one message leased
/// at a time, so it stays strictly in order, while different keys are leased to the member at once (up to the group's
/// MaxKeysInFlight per member). A slow key holds back only its own messages. Records without a key have no order to keep:
/// each is its own key.
/// </para>
/// <para>
/// <b>Acks.</b> An ack marks the offset in the partition's <see cref="AckState"/>; the committed offset advances to the
/// lowest unacked offset, and the snapshot is appended to <c>__consumer_offsets</c> before the ack returns. A lease that
/// expires (visibility timeout), a nack, a member that leaves or dies: each puts the message back at the head of its key's
/// queue, so it is delivered again, before the key's later messages.
/// </para>
/// <para>
/// <b>Assignment: cooperative sticky, aware of lineage</b> (like Kafka KIP-429). Members keep their partitions across a
/// rebalance. A partition that must move is revoked: its owner gets no new messages from it, and it moves once the owner's
/// leased messages from it are acked, nacked or expired. Only moved partitions pause. A partition is assigned only once every
/// parent (split or merge) is finished, that is fully acked up to its seal; the children of a split go to the member that held
/// the parent, the child of a merge to the holder of its left parent (lower hash range). Per-key order therefore holds across splits, merges and
/// rebalances.
/// </para>
/// </remarks>
internal sealed partial class GroupRuntime
{
    /// <summary>The most messages read ahead and held in memory per partition.</summary>
    public const int ReadAheadPerPartition = 10_000;

    private const int MaxReadBytes = 1024 * 1024;
    private const int KeptHandoffs = 1000;

    private readonly Lock _lock = new();
    private readonly OffsetsStore _offsets;
    private readonly ExchangeBroker _exchanges;
    private readonly TimeProvider _time;
    private readonly ILogger _logger;
    private readonly Dictionary<Guid, SubscribedTopic> _topics = [];
    private readonly Dictionary<Guid, TopicLayout> _seenLayouts = [];
    private readonly Dictionary<Guid, PartitionState> _partitions = [];
    private readonly Dictionary<string, MemberState> _members = new(StringComparer.Ordinal);
    private readonly Dictionary<string, string> _instances = new(StringComparer.Ordinal);
    private readonly List<PartitionHandoff> _handoffs = [];
    private ConsumerGroupSettings _settings;
    private long _nextDeliveryId;
    private long _memberSeq;
    private long _redeliveries;

    public GroupRuntime(
        Guid id, string name, ConsumerGroupSettings settings, IEnumerable<SubscribedTopic> topics, OffsetsStore offsets, ExchangeBroker exchanges,
        TimeProvider time, ILogger logger)
    {
        Id = id;
        Name = name;
        _settings = settings;
        _offsets = offsets;
        _exchanges = exchanges;
        _time = time;
        _logger = logger;
        foreach (var topic in topics)
            _topics[topic.Topic.Id] = topic;
    }

    public Guid Id { get; }

    public string Name { get; }

    public ConsumerGroupSettings Settings
    {
        get
        {
            lock (_lock)
                return _settings;
        }
    }

    public bool HasMembers
    {
        get
        {
            lock (_lock)
                return _members.Count > 0;
        }
    }

    public IReadOnlyList<string> Members
    {
        get
        {
            lock (_lock)
                return [.. _members.Values.OrderBy(m => m.Seq).Select(m => m.Id)];
        }
    }

    /// <summary>The partition moves of cooperative rebalances so far (the latest 1,000), oldest first.</summary>
    public IReadOnlyList<PartitionHandoff> Handoffs
    {
        get
        {
            lock (_lock)
                return [.. _handoffs];
        }
    }

    /// <summary>How many times a leased message went back to its key's queue (lease expired, nack, member gone).</summary>
    public long Redeliveries => Interlocked.Read(ref _redeliveries);

    // ---- Membership ----

    /// <summary>
    /// Adds a member and rebalances. A member with the instance id of a live member replaces it (static membership): it takes
    /// over the old member's partitions with no rebalance, and the old member's leased messages are delivered again.
    /// </summary>
    public string Join(string? instanceId)
    {
        lock (_lock)
        {
            var now = NowMs();
            var seq = ++_memberSeq;
            var member = new MemberState($"{instanceId ?? "member"}-{seq.ToString(System.Globalization.CultureInfo.InvariantCulture)}", instanceId, seq, now);
            if (instanceId is not null && _instances.TryGetValue(instanceId, out var oldId) && _members.TryGetValue(oldId, out var old))
            {
                foreach (var partition in _partitions.Values)
                {
                    foreach (var flight in partition.InFlight.Values.Where(f => f.Member == old).ToList())
                        Requeue(partition, flight, 0, now);
                    if (partition.Owner == old.Id)
                        partition.Owner = member.Id;
                    if (partition.Incoming == old.Id)
                        partition.Incoming = member.Id;
                }

                old.Gone = true;
                _members.Remove(old.Id);
                _members[member.Id] = member;
                _instances[instanceId] = member.Id;
                LogStaticRejoin(_logger, Name, instanceId, old.Id, member.Id);
                return member.Id;
            }

            _members[member.Id] = member;
            if (instanceId is not null)
                _instances[instanceId] = member.Id;
            LogJoined(_logger, Name, member.Id);
            Rebalance(balance: true, now, $"member {member.Id} joined");
            return member.Id;
        }
    }

    /// <summary>A graceful leave: the member's leased messages are delivered again and the group rebalances at once.</summary>
    public bool Leave(string memberId)
    {
        lock (_lock)
        {
            if (!_members.TryGetValue(memberId, out var member))
                return false;
            var now = NowMs();
            Remove(member, now);
            LogLeft(_logger, Name, memberId, "left");
            Rebalance(balance: true, now, $"member {memberId} left");
            return true;
        }
    }

    public Result<bool, ConsumerError> Heartbeat(string memberId)
    {
        lock (_lock)
        {
            if (!_members.TryGetValue(memberId, out var member))
                return Gone<bool>(memberId);
            member.LastHeartbeatMs = NowMs();
            return Result<bool, ConsumerError>.Success(true);
        }
    }

    // ---- Delivery ----

    /// <summary>Leases up to <paramref name="max"/> messages to the member, at most one per key, within its keys-in-flight limit.</summary>
    public Result<IReadOnlyList<GroupDelivery>, ConsumerError> Poll(string memberId, int max)
    {
        ArgumentOutOfRangeException.ThrowIfNegativeOrZero(max);
        lock (_lock)
        {
            if (!_members.TryGetValue(memberId, out var member))
                return Gone<IReadOnlyList<GroupDelivery>>(memberId);
            var now = NowMs();
            member.LastHeartbeatMs = now;
            Maintain(now);

            var owned = _partitions.Values.Where(p => p.Owner == member.Id && p.Incoming is null && !p.Finished).OrderBy(p => p.Id).ToList();
            var deliveries = new List<GroupDelivery>();
            if (owned.Count == 0)
                return Result<IReadOnlyList<GroupDelivery>, ConsumerError>.Success(deliveries);

            foreach (var partition in owned)
            {
                Fill(partition);
                PromoteDelayed(partition, now);
            }

            var start = (int)(member.RoundRobin++ % owned.Count);
            var maxKeys = _settings.MaxKeysInFlight;
            var progress = true;
            while (progress && deliveries.Count < max && member.InFlightCount < maxKeys)
            {
                progress = false;
                for (var i = 0; i < owned.Count && deliveries.Count < max && member.InFlightCount < maxKeys; i++)
                {
                    var partition = owned[(start + i) % owned.Count];
                    if (partition.Ready.First is not { } node)
                        continue;
                    partition.Ready.RemoveFirst();
                    node.Value.ReadyNode = null;
                    deliveries.Add(Deliver(member, partition, node.Value, now));
                    progress = true;
                }
            }

            return Result<IReadOnlyList<GroupDelivery>, ConsumerError>.Success(deliveries);
        }
    }

    /// <summary>
    /// Acks the deliveries (all or none: a stale one fails the call and changes nothing), then appends the affected partitions'
    /// snapshots to <c>__consumer_offsets</c>; returns once they are appended.
    /// </summary>
    public async Task<Result<int, ConsumerError>> AckAsync(string memberId, IReadOnlyList<GroupDelivery> deliveries, CancellationToken cancellationToken = default)
    {
        List<(OffsetKey Key, OffsetSnapshot Snapshot, long Version)> writes;
        lock (_lock)
        {
            if (!_members.TryGetValue(memberId, out var member))
                return Gone<int>(memberId);
            var now = NowMs();
            member.LastHeartbeatMs = now;
            var flights = new List<(PartitionState Partition, InFlight Flight)>(deliveries.Count);
            var seen = new HashSet<long>();
            foreach (var delivery in deliveries)
            {
                if (Leased(member, delivery) is not { } found || !seen.Add(delivery.DeliveryId))
                    return Stale<int>(delivery);
                flights.Add(found);
            }

            var touched = new HashSet<PartitionState>();
            var finished = false;
            foreach (var (partition, flight) in flights)
            {
                partition.InFlight.Remove(flight.Record.Offset);
                member.InFlightCount--;
                flight.Key.Current = null;
                partition.Acks.Ack(flight.Record.Offset);
                MakeReady(partition, flight.Key, front: false);
                Forget(partition, flight.Key);
                touched.Add(partition);
            }

            foreach (var partition in touched)
            {
                CheckHandoff(partition, now);
                finished |= !partition.Finished && IsFinished(partition);
            }

            if (finished)
                Rebalance(balance: false, now, "a sealed partition was fully acked");
            writes = [.. touched.Select(p => (new OffsetKey(Id, p.Id), p.Acks.Snapshot(_time.GetUtcNow().ToUnixTimeMilliseconds()), ++p.Version))];
        }

        await Task.WhenAll(writes.Select(w => _offsets.WriteAsync(w.Key, w.Snapshot, w.Version, cancellationToken)));
        return Result<int, ConsumerError>.Success(deliveries.Count);
    }

    /// <summary>Gives a delivery back: it is delivered again now, or after <paramref name="delay"/>, before its key's later messages.</summary>
    public Result<GroupDelivery, ConsumerError> Nack(string memberId, GroupDelivery delivery, TimeSpan delay)
    {
        if (delay < TimeSpan.Zero)
            return Result<GroupDelivery, ConsumerError>.Failure(new ConsumerError(ConsumerErrorCode.InvalidDuration, "A nack delay cannot be negative."));
        lock (_lock)
        {
            if (!_members.TryGetValue(memberId, out var member))
                return Gone<GroupDelivery>(memberId);
            var now = NowMs();
            member.LastHeartbeatMs = now;
            if (Leased(member, delivery) is not { } leased)
                return Stale<GroupDelivery>(delivery);
            var (partition, flight) = leased;
            Requeue(partition, flight, now + (long)delay.TotalMilliseconds, now);
            CheckHandoff(partition, now);
            return Result<GroupDelivery, ConsumerError>.Success(delivery);
        }
    }

    /// <summary>Extends a delivery's lease to <paramref name="extension"/> from now; returns the new expiry.</summary>
    public Result<DateTimeOffset, ConsumerError> ExtendLease(string memberId, GroupDelivery delivery, TimeSpan extension)
    {
        if (extension < TimeSpan.Zero)
            return Result<DateTimeOffset, ConsumerError>.Failure(new ConsumerError(ConsumerErrorCode.InvalidDuration, "A lease extension cannot be negative."));
        lock (_lock)
        {
            if (!_members.TryGetValue(memberId, out var member))
                return Gone<DateTimeOffset>(memberId);
            var now = NowMs();
            member.LastHeartbeatMs = now;
            if (Leased(member, delivery) is not { } leased)
                return Stale<DateTimeOffset>(delivery);
            var flight = leased.Flight;
            flight.LeaseExpiresMs = now + (long)extension.TotalMilliseconds;
            return Result<DateTimeOffset, ConsumerError>.Success(DateTimeOffset.FromUnixTimeMilliseconds(flight.LeaseExpiresMs));
        }
    }

    public Result<MemberAssignment, ConsumerError> Assignment(string memberId)
    {
        lock (_lock)
        {
            if (!_members.ContainsKey(memberId))
                return Gone<MemberAssignment>(memberId);
            var owned = _partitions.Values.Where(p => p.Owner == memberId && p.Incoming is null).Select(p => p.Id).Order().ToList();
            var revoking = _partitions.Values.Where(p => p.Owner == memberId && p.Incoming is not null).Select(p => p.Id).Order().ToList();
            var incoming = _partitions.Values.Where(p => p.Incoming == memberId).Select(p => p.Id).Order().ToList();
            return Result<MemberAssignment, ConsumerError>.Success(new MemberAssignment(owned, revoking, incoming));
        }
    }

    /// <summary>The owner of every assigned partition (the new owner when it is moving).</summary>
    public IReadOnlyDictionary<Guid, string> Owners
    {
        get
        {
            lock (_lock)
                return _partitions.Values.Where(p => (p.Incoming ?? p.Owner) is not null).ToDictionary(p => p.Id, p => (p.Incoming ?? p.Owner)!);
        }
    }

    // ---- Maintenance ----

    /// <summary>Declares members dead after the session timeout, expires leases, and follows splits, merges and drained parents.</summary>
    public void Tick()
    {
        lock (_lock)
            Maintain(NowMs());
    }

    /// <summary>The partitions whose data retention deleted and that this group finished: their offsets records can go.</summary>
    public IReadOnlyList<Guid> RetiredAndFinished()
    {
        lock (_lock)
        {
            return [.. _partitions.Values.Where(p => p.Finished && p.Topic.Topic.Handle(p.Id)?.Log is null && _offsets.Get(new OffsetKey(Id, p.Id)) is not null)
                .Select(p => p.Id)];
        }
    }

    public void UpdateSettings(ConsumerGroupSettings settings)
    {
        lock (_lock)
            _settings = settings;
    }

    /// <summary>Replaces the subscribed topics: partitions of topics no longer read are dropped, new ones are assigned.</summary>
    public void UpdateSubscriptions(IReadOnlyList<SubscribedTopic> topics)
    {
        lock (_lock)
        {
            var ids = topics.Select(t => t.Topic.Id).ToHashSet();
            foreach (var gone in _topics.Keys.Where(id => !ids.Contains(id)).ToList())
            {
                _topics.Remove(gone);
                _seenLayouts.Remove(gone);
                foreach (var partition in _partitions.Values.Where(p => p.Topic.Topic.Id == gone).ToList())
                {
                    foreach (var flight in partition.InFlight.Values)
                        flight.Member.InFlightCount--;
                    _partitions.Remove(partition.Id);
                }
            }

            foreach (var topic in topics)
                _topics[topic.Topic.Id] = topic;
            Rebalance(balance: true, NowMs(), "subscriptions changed");
        }
    }

    private void Maintain(long now)
    {
        var dead = _members.Values.Where(m => now - m.LastHeartbeatMs >= _settings.SessionTimeoutMs).ToList();
        foreach (var member in dead)
        {
            Remove(member, now);
            LogLeft(_logger, Name, member.Id, "declared dead: no heartbeat within the session timeout");
        }

        foreach (var partition in _partitions.Values)
        {
            List<InFlight>? expired = null;
            foreach (var flight in partition.InFlight.Values)
            {
                if (flight.LeaseExpiresMs <= now)
                    (expired ??= []).Add(flight);
            }

            if (expired is null)
                continue;
            foreach (var flight in expired)
                Requeue(partition, flight, 0, now);
            CheckHandoff(partition, now);
        }

        var topologyChanged = _topics.Values.Any(t => !_seenLayouts.TryGetValue(t.Topic.Id, out var seen) || !ReferenceEquals(seen, t.Topic.Layout));
        var finished = _partitions.Values.Any(p => !p.Finished && IsFinished(p));
        if (dead.Count > 0)
            Rebalance(balance: true, now, "members declared dead");
        else if (topologyChanged || finished)
            Rebalance(balance: false, now, topologyChanged ? "the partitions changed (split or merge)" : "a sealed partition was fully acked");
    }

    // ---- Assignment ----

    private void Rebalance(bool balance, long now, string reason)
    {
        RefreshTopology();
        var eligible = new List<PartitionState>();
        foreach (var partition in _partitions.Values.OrderBy(p => p.Info.CreatedAt).ThenBy(p => p.Id))
        {
            if (IsFinished(partition))
            {
                if (!partition.Finished)
                {
                    partition.Finished = true;
                    partition.LastOwner = partition.Owner ?? partition.LastOwner;
                    LogFinished(_logger, Name, partition.Id, partition.Acks.Committed);
                }

                partition.Owner = null;
                partition.Incoming = null;
                continue;
            }

            if (ParentsFinished(partition))
                eligible.Add(partition);
        }

        var alive = _members.Values.OrderBy(m => m.Seq).ToList();
        if (alive.Count == 0)
            return;

        var load = alive.ToDictionary(m => m.Id, _ => 0, StringComparer.Ordinal);
        foreach (var partition in eligible)
        {
            if ((partition.Incoming ?? partition.Owner) is { } owner && load.ContainsKey(owner))
                load[owner]++;
        }

        foreach (var partition in eligible.Where(p => p.Owner is null))
        {
            var lineage = LineageOwner(partition);
            var target = lineage ?? load.OrderBy(kv => kv.Value).ThenBy(kv => _members[kv.Key].Seq).First().Key;
            partition.Owner = target;
            load[target]++;
            RecordHandoff(partition.Id, null, target, now, now);
            LogAssigned(_logger, Name, partition.Id, target, lineage is null ? "unowned partition" : "lineage: it holds the parent", reason);
        }

        if (!balance)
            return;

        while (true)
        {
            var most = load.OrderByDescending(kv => kv.Value).ThenBy(kv => _members[kv.Key].Seq).First();
            var least = load.OrderBy(kv => kv.Value).ThenBy(kv => _members[kv.Key].Seq).First();
            if (most.Value - least.Value <= 1)
                break;
            var candidate = eligible
                .Where(p => p.Owner == most.Key && p.Incoming is null)
                .OrderBy(p => p.InFlight.Count)
                .ThenByDescending(p => p.Id)
                .FirstOrDefault();
            if (candidate is null)
                break;

            load[most.Key]--;
            load[least.Key]++;
            if (candidate.InFlight.Values.Any(f => f.Member.Id == candidate.Owner))
            {
                candidate.Incoming = least.Key;
                candidate.RevokedAtMs = now;
                LogRevoked(_logger, Name, candidate.Id, most.Key, least.Key, reason);
            }
            else
            {
                candidate.Owner = least.Key;
                RecordHandoff(candidate.Id, most.Key, least.Key, now, now);
                LogAssigned(_logger, Name, candidate.Id, least.Key, $"moved from {most.Key} (nothing leased)", reason);
            }
        }
    }

    /// <summary>Creates the state of every partition of the subscribed topics and records the layouts seen.</summary>
    private void RefreshTopology()
    {
        foreach (var topic in _topics.Values)
        {
            var layout = topic.Topic.Layout;
            _seenLayouts[topic.Topic.Id] = layout;
            foreach (var info in layout.Partitions)
            {
                if (_partitions.TryGetValue(info.Id, out var state))
                {
                    state.Info = info;
                    continue;
                }

                var log = topic.Topic.Handle(info.Id)?.Log;
                var snapshot = _offsets.Get(new OffsetKey(Id, info.Id));
                var acks = snapshot is null ? new AckState(0) : new AckState(snapshot);
                var start = LogStart(log);
                acks.AdvanceTo(start);
                _partitions[info.Id] = new PartitionState(info, topic, acks, acks.Committed);
            }
        }
    }

    private static long LogStart(PartitionLog? log)
    {
        try
        {
            return log?.LogStartOffset ?? 0;
        }
        catch (ObjectDisposedException)
        {
            return 0;
        }
    }

    private bool IsFinished(PartitionState partition)
    {
        if (partition.Info.Seal is not { } seal)
            return false;
        var log = partition.Topic.Topic.Handle(partition.Id)?.Log;
        return log is null || partition.Acks.Committed >= seal.EndOffset || LogStart(log) >= seal.EndOffset;
    }

    private bool ParentsFinished(PartitionState partition)
    {
        foreach (var parentId in partition.Info.Parents)
        {
            if (_partitions.TryGetValue(parentId, out var parent) && !(parent.Finished || IsFinished(parent)))
                return false;
        }

        return true;
    }

    /// <summary>
    /// The live member that held a parent of the partition: the parent of a split, or for a merge the left parent (lower hash
    /// range) and then the right one. Null when no live member held one.
    /// </summary>
    private string? LineageOwner(PartitionState partition)
    {
        var parents = partition.Info.Parents
            .Select(id => _partitions.GetValueOrDefault(id))
            .OfType<PartitionState>()
            .OrderBy(p => p.Info.Range.Start);
        foreach (var parent in parents)
        {
            if ((parent.Owner ?? parent.LastOwner) is { } owner && _members.ContainsKey(owner))
                return owner;
        }

        return null;
    }

    private void CheckHandoff(PartitionState partition, long now)
    {
        if (partition.Incoming is not { } target || partition.InFlight.Values.Any(f => f.Member.Id == partition.Owner))
            return;
        var from = partition.Owner;
        partition.Owner = target;
        partition.Incoming = null;
        RecordHandoff(partition.Id, from, target, partition.RevokedAtMs, now);
        LogAssigned(_logger, Name, partition.Id, target, $"moved from {from} once its leased messages were done", "cooperative rebalance");
    }

    private void RecordHandoff(Guid partitionId, string? from, string to, long revokedAtMs, long handedOverAtMs)
    {
        _handoffs.Add(new PartitionHandoff(partitionId, from, to, revokedAtMs, handedOverAtMs));
        if (_handoffs.Count > KeptHandoffs)
            _handoffs.RemoveRange(0, _handoffs.Count - KeptHandoffs);
    }

    private void Remove(MemberState member, long now)
    {
        member.Gone = true;
        _members.Remove(member.Id);
        if (member.InstanceId is { } instance && _instances.TryGetValue(instance, out var current) && current == member.Id)
            _instances.Remove(instance);

        foreach (var partition in _partitions.Values)
        {
            foreach (var flight in partition.InFlight.Values.Where(f => f.Member == member).ToList())
                Requeue(partition, flight, 0, now);
            if (partition.Owner == member.Id)
            {
                if (partition.Incoming is { } incoming)
                {
                    partition.Owner = incoming;
                    partition.Incoming = null;
                    RecordHandoff(partition.Id, member.Id, incoming, partition.RevokedAtMs, now);
                }
                else
                {
                    partition.LastOwner = member.Id;
                    partition.Owner = null;
                }
            }

            if (partition.Incoming == member.Id)
                partition.Incoming = null;
        }
    }

    // ---- Buffers and leases ----

    /// <summary>Reads the partition's log into the key queues, up to the read-ahead limit; acked offsets and gaps are skipped.</summary>
    private void Fill(PartitionState partition)
    {
        var log = partition.Topic.Topic.Handle(partition.Id)?.Log;
        if (log is null)
            return;
        try
        {
            var end = partition.Info.Seal?.EndOffset ?? log.LogEndOffset;
            while (partition.Fetch < end && partition.Buffered < ReadAheadPerPartition)
            {
                var read = log.Read(partition.Fetch, MaxReadBytes);
                if (read.IsFailure)
                {
                    if (read.Error.LogStartOffset > partition.Fetch)
                    {
                        partition.Acks.AdvanceTo(read.Error.LogStartOffset); // retention deleted what was not read yet
                        partition.Fetch = read.Error.LogStartOffset;
                        continue;
                    }

                    break;
                }

                var expected = partition.Fetch;
                foreach (var record in read.Value.Records)
                {
                    if (record.Offset < partition.Fetch)
                        continue;
                    if (record.Offset >= end)
                        break;
                    if (record.Offset > expected)
                        partition.Acks.Ack(expected, record.Offset); // no record there (compaction): nothing to deliver
                    expected = record.Offset + 1;
                    if (partition.Acks.IsAcked(record.Offset))
                        continue;
                    if (record.IsReserved)
                    {
                        partition.Acks.Ack(record.Offset);
                        continue;
                    }

                    Enqueue(partition, record);
                }

                var next = Math.Min(read.Value.NextOffset, end);
                if (next <= partition.Fetch)
                    break;
                if (expected < next)
                    partition.Acks.Ack(expected, next);
                partition.Fetch = next;
            }
        }
        catch (ObjectDisposedException)
        {
            // the partition was retired or its topic closed while we read
        }
    }

    private void Enqueue(PartitionState partition, LogRecord record)
    {
        KeyQueue queue;
        if (record.Key is not { } key)
        {
            queue = new KeyQueue(null);
        }
        else if (!partition.Keys.TryGetValue(key, out queue!))
        {
            queue = new KeyQueue(key);
            partition.Keys[key] = queue;
        }

        queue.Messages.AddLast(new Pending(record, 0));
        partition.Buffered++;
        MakeReady(partition, queue, front: false);
    }

    private GroupDelivery Deliver(MemberState member, PartitionState partition, KeyQueue queue, long now)
    {
        var pending = queue.Messages.First!.Value;
        queue.Messages.RemoveFirst();
        partition.Buffered--;
        var flight = new InFlight(++_nextDeliveryId, member, queue, pending.Record, pending.Attempts + 1, now + _settings.VisibilityTimeoutMs);
        partition.InFlight[pending.Record.Offset] = flight;
        queue.Current = flight;
        member.InFlightCount++;

        var message = pending.Record;
        string? routingKey = null;
        if (partition.Topic.Queue is not null && message.IsPointer && message.Value is { } pointer)
            (message, routingKey) = _exchanges.Resolve(PointerRecord.Decode(pointer));
        else if (partition.Topic.Queue is not null)
            routingKey = "";

        return new GroupDelivery(
            flight.DeliveryId, partition.Topic.Topic.Name, partition.Topic.Queue, partition.Id, pending.Record.Offset, flight.Attempt, message, routingKey,
            DateTimeOffset.FromUnixTimeMilliseconds(flight.LeaseExpiresMs));
    }

    /// <summary>Puts a leased message back at the head of its key's queue, ready at <paramref name="notBeforeMs"/>.</summary>
    private void Requeue(PartitionState partition, InFlight flight, long notBeforeMs, long now)
    {
        partition.InFlight.Remove(flight.Record.Offset);
        flight.Member.InFlightCount--;
        var queue = flight.Key;
        queue.Current = null;
        queue.Messages.AddFirst(new Pending(flight.Record, flight.Attempt));
        partition.Buffered++;
        Interlocked.Increment(ref _redeliveries);
        if (queue.Key is not null && !partition.Keys.ContainsKey(queue.Key))
            partition.Keys[queue.Key] = queue;
        if (notBeforeMs > now)
        {
            queue.NotBeforeMs = notBeforeMs;
            if (!queue.IsDelayed)
            {
                queue.IsDelayed = true;
                partition.Delayed.Add(queue);
            }
        }
        else
        {
            MakeReady(partition, queue, front: true);
        }
    }

    private static void MakeReady(PartitionState partition, KeyQueue queue, bool front)
    {
        if (queue.Current is not null || queue.Messages.Count == 0 || queue.ReadyNode is not null || queue.IsDelayed)
            return;
        queue.ReadyNode = front ? partition.Ready.AddFirst(queue) : partition.Ready.AddLast(queue);
    }

    private static void PromoteDelayed(PartitionState partition, long now)
    {
        if (partition.Delayed.Count == 0)
            return;
        foreach (var queue in partition.Delayed.Where(q => q.NotBeforeMs <= now).ToList())
        {
            partition.Delayed.Remove(queue);
            queue.IsDelayed = false;
            MakeReady(partition, queue, front: true);
        }
    }

    private static void Forget(PartitionState partition, KeyQueue queue)
    {
        if (queue.Key is not null && queue.Current is null && queue.Messages.Count == 0 && !queue.IsDelayed)
            partition.Keys.Remove(queue.Key);
    }

    private (PartitionState Partition, InFlight Flight)? Leased(MemberState member, GroupDelivery delivery) =>
        _partitions.TryGetValue(delivery.PartitionId, out var partition)
        && partition.InFlight.TryGetValue(delivery.Offset, out var flight)
        && flight.DeliveryId == delivery.DeliveryId
        && flight.Member == member
            ? (partition, flight)
            : null;

    private long NowMs() => _time.GetUtcNow().ToUnixTimeMilliseconds();

    private static Result<T, ConsumerError> Gone<T>(string memberId) where T : notnull =>
        Result<T, ConsumerError>.Failure(new ConsumerError(ConsumerErrorCode.MemberGone, $"Member {memberId} left the group, was declared dead or was replaced."));

    private static Result<T, ConsumerError> Stale<T>(GroupDelivery delivery) where T : notnull =>
        Result<T, ConsumerError>.Failure(new ConsumerError(
            ConsumerErrorCode.LeaseExpired,
            $"Delivery {delivery.DeliveryId} (partition {delivery.PartitionId}, offset {delivery.Offset}) is not leased to this member any more."));

    // ---- State ----

    private sealed class MemberState(string id, string? instanceId, long seq, long now)
    {
        public string Id => id;
        public string? InstanceId => instanceId;
        public long Seq => seq;
        public long LastHeartbeatMs { get; set; } = now;
        public int InFlightCount { get; set; }
        public long RoundRobin { get; set; }
        public bool Gone { get; set; }
    }

    private sealed class PartitionState(PartitionInfo info, SubscribedTopic topic, AckState acks, long fetch)
    {
        public Guid Id { get; } = info.Id;
        public PartitionInfo Info { get; set; } = info;
        public SubscribedTopic Topic => topic;
        public AckState Acks => acks;
        public long Fetch { get; set; } = fetch;
        public Dictionary<byte[], KeyQueue> Keys { get; } = new(ByteKeyComparer.Instance);
        public LinkedList<KeyQueue> Ready { get; } = new();
        public List<KeyQueue> Delayed { get; } = [];
        public int Buffered { get; set; }
        public Dictionary<long, InFlight> InFlight { get; } = [];
        public string? Owner { get; set; }
        public string? Incoming { get; set; }
        public long RevokedAtMs { get; set; }
        public string? LastOwner { get; set; }
        public long Version { get; set; }
        public bool Finished { get; set; }
    }

    private sealed class KeyQueue(byte[]? key)
    {
        public byte[]? Key => key;
        public LinkedList<Pending> Messages { get; } = new();
        public InFlight? Current { get; set; }
        public LinkedListNode<KeyQueue>? ReadyNode { get; set; }
        public long NotBeforeMs { get; set; }
        public bool IsDelayed { get; set; }
    }

    private readonly record struct Pending(LogRecord Record, int Attempts);

    private sealed class InFlight(long deliveryId, MemberState member, KeyQueue key, LogRecord record, int attempt, long leaseExpiresMs)
    {
        public long DeliveryId => deliveryId;
        public MemberState Member => member;
        public KeyQueue Key => key;
        public LogRecord Record => record;
        public int Attempt => attempt;
        public long LeaseExpiresMs { get; set; } = leaseExpiresMs;
    }

    private sealed class ByteKeyComparer : IEqualityComparer<byte[]>
    {
        public static readonly ByteKeyComparer Instance = new();

        public bool Equals(byte[]? x, byte[]? y) => ReferenceEquals(x, y) || (x is not null && y is not null && x.AsSpan().SequenceEqual(y));

        public int GetHashCode(byte[] obj)
        {
            var hash = new HashCode();
            hash.AddBytes(obj);
            return hash.ToHashCode();
        }
    }

    [LoggerMessage(Level = LogLevel.Information, Message = "Group {Group}: member {Member} joined.")]
    private static partial void LogJoined(ILogger logger, string group, string member);

    [LoggerMessage(Level = LogLevel.Information, Message = "Group {Group}: member {Member} {How}; its leased messages will be delivered again.")]
    private static partial void LogLeft(ILogger logger, string group, string member, string how);

    [LoggerMessage(Level = LogLevel.Information, Message = "Group {Group}: static member {InstanceId} rejoined as {NewMember} (was {OldMember}) and kept its partitions.")]
    private static partial void LogStaticRejoin(ILogger logger, string group, string instanceId, string oldMember, string newMember);

    [LoggerMessage(Level = LogLevel.Information, Message = "Group {Group}: partition {PartitionId} assigned to {Member} ({How}; {Reason}).")]
    private static partial void LogAssigned(ILogger logger, string group, Guid partitionId, string member, string how, string reason);

    [LoggerMessage(Level = LogLevel.Information, Message = "Group {Group}: partition {PartitionId} revoked from {From} for {To} ({Reason}); it pauses until {From}'s leased messages from it are done.")]
    private static partial void LogRevoked(ILogger logger, string group, Guid partitionId, string from, string to, string reason);

    [LoggerMessage(Level = LogLevel.Information, Message = "Group {Group}: sealed partition {PartitionId} is fully acked (committed offset {Committed}); its children can be assigned.")]
    private static partial void LogFinished(ILogger logger, string group, Guid partitionId, long committed);
}
