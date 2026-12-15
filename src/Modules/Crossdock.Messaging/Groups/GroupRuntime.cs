using Crossdock.Kernel;
using Crossdock.Messaging.Broker;
using Crossdock.Messaging.Exchanges;
using Crossdock.Messaging.Exchanges.StoreOnce;
using Crossdock.Messaging.Groups.DeadLetters;
using Crossdock.Messaging.Groups.Offsets;
using Crossdock.Messaging.Groups.Priority;
using Crossdock.Messaging.Groups.Retries;
using Crossdock.Messaging.Scheduling;
using Crossdock.Messaging.Storage;
using Crossdock.Messaging.Topics;
using Microsoft.Extensions.Logging;

namespace Crossdock.Messaging.Groups;

/// <summary>A topic a running group reads: its open log, the queue's name when it is a queue's topic, and its retry policy.</summary>
internal sealed record SubscribedTopic(TopicLog Topic, string? Queue, RetryPolicy Retry);

/// <summary>Why a message failed an attempt.</summary>
internal enum FailureKind
{
    /// <summary>The member nacked it.</summary>
    Nack,

    /// <summary>Its lease expired (visibility timeout) before it was acked.</summary>
    VisibilityTimeout,

    /// <summary>MSG 7: its time to live ran out before the group delivered it (dead-lettered without parking its key).</summary>
    Expired,
}

/// <summary>What a group runtime needs from the module (MSG 8: the cancelled requests to skip, and the dead-letter reply).</summary>
internal sealed record GroupServices(
    OffsetsStore Offsets, ExchangeBroker Exchanges, Crossdock.Resilience.IJitterSource Jitter, DeadLetterQueues DeadLetters, DeadLetterAuditSink Audit, TimeProvider Time,
    MessageBroker Broker, RequestReply.RequestReplyBroker Requests);

/// <summary>
/// One consumer group as it runs in this process: its live members, which member owns which partition, and every
/// partition's delivery state (read-ahead buffer by key, leased messages, acks, retries and parked keys). Built when the group
/// is first used and rebuilt after a restart from <c>__consumer_offsets</c>; nothing here is stored except the acks, the
/// failed attempts, the parked keys and the redrive state.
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
/// <b>Retries (MSG 5).</b> A nack and a lease that expires are failed attempts, saved in the snapshot; a member that leaves,
/// dies or is replaced is not the message's fault and does not count. After a failed attempt the message waits, at the head
/// of its key's queue, a random time from 0 to the subscription's backoff (full jitter), or exactly the delay a nack gives.
/// After the policy's most attempts it is given up on: it goes to the subscription's dead-letter queue and its key is parked.
/// The key's later messages are held (left unacked in the log, not buffered), in order, while every other key keeps flowing,
/// until a redrive of the letter is processed or an operator releases the key. A keyless record holds nothing, so it is
/// dead-lettered without a park.
/// </para>
/// <para>
/// <b>Assignment: cooperative sticky, aware of lineage</b> (like Kafka KIP-429). Members keep their partitions across a
/// rebalance. A partition that must move is revoked: its owner gets no new messages from it, and it moves once the owner's
/// leased messages from it are acked, nacked or expired. Only moved partitions pause. A partition is assigned only once every
/// parent (split or merge) is finished, that is fully acked up to its seal, or drained: acked up to its seal except the held
/// messages of its parked keys. A drained parent's parks are carried over to the child each key hashes to, so the key's
/// messages there wait until it is done in the parent; the parent's held messages run first, then the child's. Per-key order
/// therefore holds across splits, merges, rebalances and parks.
/// </para>
/// </remarks>
internal sealed partial class GroupRuntime
{
    /// <summary>The most messages read ahead and held in memory per partition.</summary>
    public const int ReadAheadPerPartition = 10_000;

    private const int MaxReadBytes = 1024 * 1024;
    private const int KeptHandoffs = 1000;

    private readonly Lock _lock = new();
    private readonly GroupServices _services;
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
    private long _failedAttempts;
    private long _expired;
    private long _skippedCancelled;

    public GroupRuntime(Guid id, string name, ConsumerGroupSettings settings, IEnumerable<SubscribedTopic> topics, GroupServices services, ILogger logger)
    {
        Id = id;
        Name = name;
        _settings = settings;
        _services = services;
        _logger = logger;
        foreach (var topic in topics)
            _topics[topic.Topic.Id] = topic;
    }

    public Guid Id { get; }

    public string Name { get; }

    private OffsetsStore Offsets => _services.Offsets;

    private TimeProvider Time => _services.Time;

    /// <summary>The broker's clock, which every time decision of the group uses.</summary>
    public TimeProvider Clock => _services.Time;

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

    /// <summary>How many failed attempts (nacks and expired leases) the group has seen.</summary>
    public long FailedAttempts => Interlocked.Read(ref _failedAttempts);

    /// <summary>MSG 7: how many messages expired (their TTL ran out) when the group would have delivered them.</summary>
    public long Expired => Interlocked.Read(ref _expired);

    /// <summary>MSG 8: how many cancelled requests the group skipped (acked unseen) instead of delivering them.</summary>
    public long SkippedCancelled => Interlocked.Read(ref _skippedCancelled);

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
                        Release(partition, flight, now);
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

            var owned = _partitions.Values.Where(p => p.Owner == member.Id && p.Incoming is null && !p.Finished && !p.Paused).OrderBy(p => p.Id).ToList();
            var deliveries = new List<GroupDelivery>();
            if (owned.Count == 0 || _draining)
                return Result<IReadOnlyList<GroupDelivery>, ConsumerError>.Success(deliveries);

            var expiredBefore = Interlocked.Read(ref _expired);
            foreach (var partition in owned)
            {
                RefreshLanes(partition);
                if (partition.Redrive is null)
                    Fill(partition);
                else
                    FillRedrive(partition);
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
                    if (NextReady(partition, now) is not { } queue)
                        continue;
                    deliveries.Add(Deliver(member, partition, queue, now));
                    progress = true;
                }
            }

            if (Interlocked.Read(ref _expired) != expiredBefore)
                StartPump(); // expired messages go to the dead-letter queue (the append is outside the lock)
            return Result<IReadOnlyList<GroupDelivery>, ConsumerError>.Success(deliveries);
        }
    }

    /// <summary>
    /// Acks the deliveries (all or none: a stale one fails the call and changes nothing), then appends the affected partitions'
    /// snapshots to <c>__consumer_offsets</c>; returns once they are appended. A redriven letter's completion is audited
    /// first (once per letter), then its DLQ state, then the source partition whose parked key it resumes.
    /// </summary>
    public async Task<Result<int, ConsumerError>> AckAsync(string memberId, IReadOnlyList<GroupDelivery> deliveries, CancellationToken cancellationToken = default)
    {
        if (deliveries.Any(d => d.Redrive is not null))
        {
            lock (_lock)
            {
                if (!_members.TryGetValue(memberId, out var member))
                    return Gone<int>(memberId);
                foreach (var delivery in deliveries)
                {
                    if (Leased(member, delivery) is null)
                        return Stale<int>(delivery);
                }
            }

            await _services.Audit.RedrivesCompletedAsync(Id, [.. deliveries.Select(d => d.Redrive).OfType<RedriveDelivery>()], cancellationToken);
        }

        List<Write> writes;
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
                partition.Retries.Remove(flight.Record.Offset);
                if (partition.Redrive is { } redrive && flight.Letter is { } letter)
                {
                    redrive.Resolve(flight.Record.Offset);
                    if (ResumeParkedOn(redrive.SourceTopicId, letter.Headers.SourcePartitionId, flight.Record.Key, letter.Headers.Id) is { } source)
                        touched.Add(source);
                }

                MakeReady(partition, flight.Key, front: false);
                Forget(partition, flight.Key);
                touched.Add(partition);
            }

            LeaseRemoved();

            foreach (var partition in touched)
            {
                CheckHandoff(partition, now);
                finished |= !partition.Finished && IsFinished(partition);
            }

            if (finished)
                Rebalance(balance: false, now, "a sealed partition was fully acked");
            writes = [.. touched.OrderBy(p => p.Redrive is null ? 1 : 0).Select(Snapshot)];
        }

        await WriteInOrderAsync(writes, cancellationToken);
        return Result<int, ConsumerError>.Success(deliveries.Count);
    }

    /// <summary>
    /// Gives a delivery back as a failed attempt, saved before this returns. It is delivered again, before its key's later
    /// messages, after <paramref name="delay"/> when one is given, or else after the subscription's backoff. At the policy's
    /// most attempts it is given up on: it is in the dead-letter queue, with <paramref name="reason"/>, when this returns, and
    /// its key is parked. MSG 9: when <paramref name="retryable"/> is false it is given up on now, whatever its attempt (a
    /// message that can never succeed, such as one that cannot be decoded), recorded as a Nack failure.
    /// </summary>
    public async Task<Result<GroupDelivery, ConsumerError>> NackAsync(
        string memberId, GroupDelivery delivery, TimeSpan? delay, string? reason = null, CancellationToken cancellationToken = default, bool retryable = true)
    {
        if (delay < TimeSpan.Zero)
            return Result<GroupDelivery, ConsumerError>.Failure(new ConsumerError(ConsumerErrorCode.InvalidDuration, "A nack delay cannot be negative."));
        Write write;
        bool gaveUp;
        lock (_lock)
        {
            if (!_members.TryGetValue(memberId, out var member))
                return Gone<GroupDelivery>(memberId);
            var now = NowMs();
            member.LastHeartbeatMs = now;
            if (Leased(member, delivery) is not { } leased)
                return Stale<GroupDelivery>(delivery);
            var (partition, flight) = leased;
            gaveUp = Fail(partition, flight, FailureKind.Nack, reason, delay is { } d ? (long)d.TotalMilliseconds : null, now, giveUpNow: !retryable);
            CheckHandoff(partition, now);
            write = Snapshot(partition);
        }

        await WriteInOrderAsync([write], cancellationToken);
        if (gaveUp)
            await PumpDeadLettersAsync(cancellationToken);
        return Result<GroupDelivery, ConsumerError>.Success(delivery);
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

    /// <summary>Builds the partition states (with their saved retries and parks) before the first member joins.</summary>
    public void Initialize()
    {
        lock (_lock)
            RefreshTopology();
    }

    /// <summary>Declares members dead after the session timeout, expires leases, and follows splits, merges, drained parents and parks.</summary>
    public void Tick()
    {
        lock (_lock)
            Maintain(NowMs());
    }

    /// <summary>The snapshots changed since they were last written (failed attempts, carried-over parks), to append now.</summary>
    public IReadOnlyList<Write> DirtyWrites()
    {
        lock (_lock)
            return [.. _partitions.Values.Where(p => p.Dirty && !p.Paused).OrderBy(p => p.Redrive is null ? 1 : 0).Select(Snapshot)];
    }

    /// <summary>Appends snapshots: dead-letter queue states first, then source partitions (the order recovery relies on).</summary>
    public async Task WriteInOrderAsync(IReadOnlyList<Write> writes, CancellationToken cancellationToken = default)
    {
        var redrive = writes.Where(w => w.Key.Type == OffsetRecord.RedriveStateType).ToList();
        if (redrive.Count > 0)
            await Task.WhenAll(redrive.Select(w => Offsets.WriteAsync(w.Key, w.Snapshot, w.Version, cancellationToken)));
        await Task.WhenAll(writes.Where(w => w.Key.Type != OffsetRecord.RedriveStateType).Select(w => Offsets.WriteAsync(w.Key, w.Snapshot, w.Version, cancellationToken)));
    }

    /// <summary>The partitions whose data retention deleted and that this group finished: their offsets records can go.</summary>
    public IReadOnlyList<Guid> RetiredAndFinished()
    {
        lock (_lock)
        {
            return [.. _partitions.Values.Where(p => p.Redrive is null && p.Finished && p.Topic.Topic.Handle(p.Id)?.Log is null && Offsets.Get(new OffsetKey(Id, p.Id)) is not null)
                .Select(p => p.Id)];
        }
    }

    public void UpdateSettings(ConsumerGroupSettings settings)
    {
        lock (_lock)
            _settings = settings;
    }

    /// <summary>
    /// Replaces the subscribed topics: partitions of topics no longer read are dropped (their progress stays saved), new
    /// ones are assigned. Dead-letter queues stay: their letters can still be listed and discarded.
    /// </summary>
    public void UpdateSubscriptions(IReadOnlyList<SubscribedTopic> topics)
    {
        lock (_lock)
        {
            var ids = topics.Select(t => t.Topic.Id).ToHashSet();
            foreach (var gone in _topics.Keys.Where(id => !ids.Contains(id)).ToList())
            {
                _topics.Remove(gone);
                _seenLayouts.Remove(gone);
                foreach (var partition in _partitions.Values.Where(p => p.Redrive is null && p.Topic.Topic.Id == gone).ToList())
                {
                    foreach (var flight in partition.InFlight.Values)
                        flight.Member.InFlightCount--;
                    _partitions.Remove(partition.Id);
                }
            }

            LeaseRemoved();

            foreach (var topic in topics)
                _topics[topic.Topic.Id] = topic;
            foreach (var partition in _partitions.Values)
            {
                if (partition.Redrive is { } redrive)
                {
                    redrive.Source = _topics.GetValueOrDefault(redrive.SourceTopicId);
                    partition.Topic = redrive.Source ?? partition.Topic;
                    if (redrive.Source is null)
                        UnassignRedrive(partition);
                }
                else
                {
                    partition.Topic = _topics[partition.Topic.Topic.Id]; // a changed retry policy applies to the next failure
                }
            }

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
                Fail(partition, flight, FailureKind.VisibilityTimeout, null, null, now);
            CheckHandoff(partition, now);
        }

        MaintainParks();

        var topologyChanged = _topics.Values.Any(t => !_seenLayouts.TryGetValue(t.Topic.Id, out var seen) || !ReferenceEquals(seen, t.Topic.Layout));
        var finished = _partitions.Values.Any(p => !p.Finished && IsFinished(p));
        var assignable = _members.Count > 0 && _partitions.Values.Any(p => p.Owner is null && !p.Finished && IsAssignable(p));
        if (dead.Count > 0)
            Rebalance(balance: true, now, "members declared dead");
        else if (topologyChanged || finished || assignable)
            Rebalance(balance: false, now, topologyChanged ? "the partitions changed (split or merge)" : finished ? "a sealed partition was fully acked" : "a partition can be assigned");
    }

    // ---- Assignment ----

    private void Rebalance(bool balance, long now, string reason)
    {
        RefreshTopology();
        var eligible = new List<PartitionState>();
        foreach (var partition in _partitions.Values.OrderBy(p => p.Info.CreatedAt).ThenBy(p => p.Id))
        {
            if (partition.Paused)
                continue; // a rewind is resetting it (MSG 6): it is rebuilt, then assigned on the rebalance that follows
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

            if (IsAssignable(partition))
            {
                CarryParksOver(partition);
                eligible.Add(partition);
            }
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

    /// <summary>A partition that can have an owner: every parent finished or drained; a DLQ partition only while its source is read.</summary>
    private bool IsAssignable(PartitionState partition) =>
        partition.Redrive is { } redrive ? redrive.Source is not null : !IsFinished(partition) && ParentsFinished(partition);

    /// <summary>Creates the state of every partition of the subscribed topics (with its saved progress) and records the layouts seen.</summary>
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
                var snapshot = Offsets.Get(new OffsetKey(Id, info.Id));
                var acks = snapshot is null ? new AckState(0) : new AckState(snapshot);
                var start = LogStart(log);
                acks.AdvanceTo(start);
                var partition = new PartitionState(info, topic, acks, acks.Committed) { Version = Offsets.VersionOf(new OffsetKey(Id, info.Id)) };
                if (snapshot is not null)
                    Restore(partition, snapshot);
                _partitions[info.Id] = partition;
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
        if (partition.Redrive is not null || partition.Info.Seal is not { } seal)
            return false;
        var log = partition.Topic.Topic.Handle(partition.Id)?.Log;
        return log is null || partition.Acks.Committed >= seal.EndOffset || LogStart(log) >= seal.EndOffset;
    }

    /// <summary>
    /// True when every ancestor (parents, their parents, ...) is finished or drained. Normally a parent finishes only after
    /// its own parents did, so the parents decide; a rewind (MSG 6) can reset an older ancestor, and its descendants then wait.
    /// </summary>
    private bool ParentsFinished(PartitionState partition)
    {
        foreach (var parentId in partition.Info.Parents)
        {
            if (!_partitions.TryGetValue(parentId, out var parent))
                continue;
            if (!(parent.Finished || IsFinished(parent) || IsDrained(parent)) || !ParentsFinished(parent))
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
                Release(partition, flight, now);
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

    /// <summary>
    /// Reads the partition's log into the key queues, up to the read-ahead limit; acked offsets and gaps are skipped, and so
    /// are the held messages of parked keys (left unacked in the log until the key resumes).
    /// </summary>
    private void Fill(PartitionState partition)
    {
        var log = partition.Topic.Topic.Handle(partition.Id)?.Log;
        if (log is null)
            return;
        try
        {
            var end = partition.Info.Seal?.EndOffset ?? log.LogEndOffset;
            while (partition.Fetch < end && CanReadAhead(partition))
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

                    if (IsHeld(partition, record))
                        continue;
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

        var pending = Pend(partition, record, partition.Retries.GetValueOrDefault(record.Offset));
        queue.Messages.AddLast(pending);
        AddBuffered(partition, pending.Lane, 1);
        MakeReady(partition, queue, front: false);
    }

    private GroupDelivery Deliver(MemberState member, PartitionState partition, KeyQueue queue, long now)
    {
        var pending = queue.Messages.First!.Value;
        queue.Messages.RemoveFirst();
        AddBuffered(partition, pending.Lane, -1);
        var flight = new InFlight(++_nextDeliveryId, member, queue, pending.Record, pending.Attempts + 1, now + _settings.VisibilityTimeoutMs);
        partition.InFlight[pending.Record.Offset] = flight;
        queue.Current = flight;
        member.InFlightCount++;

        if (partition.Redrive is { } redrive)
        {
            var letter = DeadLetterFormat.Decode(pending.Record);
            flight.Letter = letter;
            var source = redrive.Source!;
            return new GroupDelivery(
                flight.DeliveryId, source.Topic.Name, source.Queue, partition.Id, pending.Record.Offset, flight.Attempt, letter.Original,
                source.Queue is null ? null : letter.Headers.RoutingKey ?? "", DateTimeOffset.FromUnixTimeMilliseconds(flight.LeaseExpiresMs))
            {
                Redrive = new RedriveDelivery(redrive.SourceTopicId, letter.Headers.Id, letter.Headers.SourcePartitionId, letter.Headers.SourceOffset, redrive.ActionOf(pending.Record.Offset)),
                IsShadow = _isShadow,
            };
        }

        var message = pending.Record;
        string? routingKey = null;
        if (partition.Topic.Queue is not null && message.IsPointer && message.Value is { } pointer)
            (message, routingKey) = _services.Exchanges.Resolve(PointerRecord.Decode(pointer));
        else if (partition.Topic.Queue is not null)
            routingKey = "";

        return new GroupDelivery(
            flight.DeliveryId, partition.Topic.Topic.Name, partition.Topic.Queue, partition.Id, pending.Record.Offset, flight.Attempt, message, routingKey,
            DateTimeOffset.FromUnixTimeMilliseconds(flight.LeaseExpiresMs))
        {
            IsShadow = _isShadow,
        };
    }

    /// <summary>
    /// A failed attempt (a nack or an expired lease), counted and saved with the next snapshot. Under the policy's most
    /// attempts, the message goes back to the head of its key's queue and waits <paramref name="delayMs"/> (a nack's own
    /// delay) or a random time up to the backoff; at the most attempts it is given up on. Returns true when it was.
    /// </summary>
    private bool Fail(PartitionState partition, InFlight flight, FailureKind kind, string? detail, long? delayMs, long now, bool giveUpNow = false)
    {
        Interlocked.Increment(ref _failedAttempts);
        var failed = flight.Attempt;
        var policy = partition.Topic.Retry;
        partition.Dirty = true;
        if (failed >= policy.MaxAttempts || giveUpNow)
        {
            GiveUp(partition, flight, new StoredCause(kind, failed, now, Truncate(detail)));
            return true;
        }

        partition.Retries[flight.Record.Offset] = failed;
        var wait = delayMs ?? RetryBackoff.WaitMs(policy, failed, _services.Jitter);
        LogRetry(_logger, Name, partition.Id, flight.Record.Offset, failed, policy.MaxAttempts, kind, wait);
        Requeue(partition, flight, failed, now + wait, now);
        return false;
    }

    /// <summary>A leased message whose member left, died or was replaced: delivered again at once; the attempt does not count.</summary>
    private void Release(PartitionState partition, InFlight flight, long now) => Requeue(partition, flight, flight.Attempt - 1, 0, now);

    /// <summary>Puts a leased message back at the head of its key's queue with <paramref name="failed"/> failed attempts, ready at <paramref name="notBeforeMs"/>.</summary>
    private void Requeue(PartitionState partition, InFlight flight, int failed, long notBeforeMs, long now)
    {
        partition.InFlight.Remove(flight.Record.Offset);
        flight.Member.InFlightCount--;
        var queue = flight.Key;
        queue.Current = null;
        var pending = Pend(partition, flight.Record, failed);
        queue.Messages.AddFirst(pending);
        AddBuffered(partition, pending.Lane, 1);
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

        LeaseRemoved();
    }

    /// <summary>
    /// Makes the key ready, in the lane of its head message (MSG 7): a key waits in the lane of its oldest unfinished
    /// message, so a later high message never overtakes the key's earlier ones.
    /// </summary>
    private static void MakeReady(PartitionState partition, KeyQueue queue, bool front)
    {
        if (queue.Current is not null || queue.Messages.Count == 0 || queue.ReadyNode is not null || queue.IsDelayed)
            return;
        var lane = partition.Ready[(int)queue.Messages.First!.Value.Lane];
        queue.ReadyNode = front ? lane.AddFirst(queue) : lane.AddLast(queue);
    }

    /// <summary>
    /// The next key to deliver from: the lane the scheduler picks among those with a key ready (MSG 7; a partition without
    /// lanes has every key in the normal lane). A key whose head message has expired gives it to the dead-letter queue and
    /// is looked at again (MSG 7: checked every time the group would deliver; never for a redrive, which ignores TTL). MSG 8:
    /// a request whose caller cancelled it is skipped the same way (acked, recorded, never delivered).
    /// </summary>
    private KeyQueue? NextReady(PartitionState partition, long now)
    {
        while (true)
        {
            LinkedList<KeyQueue> list;
            if (partition.Scheduler is { } scheduler)
            {
                var ready = LaneSet.None;
                for (var lane = 0; lane < partition.Ready.Length; lane++)
                {
                    if (partition.Ready[lane].Count > 0)
                        ready |= LaneSets.Of((PriorityLane)lane);
                }

                if (scheduler.Next(ready) is not { } picked)
                    return null;
                list = partition.Ready[(int)picked];
            }
            else
            {
                list = partition.Ready.FirstOrDefault(l => l.Count > 0) ?? partition.Ready[(int)PriorityLane.Normal];
            }

            if (list.First is not { } node)
                return null;
            list.RemoveFirst();
            var queue = node.Value;
            queue.ReadyNode = null;
            if (partition.Redrive is null && TimeToLive.IsExpired(queue.Messages.First!.Value.ExpiresAtMs, now))
            {
                Expire(partition, queue, now);
                continue;
            }

            if (partition.Redrive is null && queue.Messages.First!.Value.CorrelationId is { } request && _services.Requests.IsCancelled(request))
            {
                SkipCancelled(partition, queue, request);
                continue;
            }

            return queue;
        }
    }

    /// <summary>MSG 7: follows the queue's lanes: a scheduler with its current weights, or none for a topic or a queue without lanes.</summary>
    private void RefreshLanes(PartitionState partition)
    {
        var cycle = partition.Redrive is null && partition.Topic.Queue is { } queue ? _services.Exchanges.FindQueue(queue)?.Lanes : null;
        if (cycle is null)
            partition.Scheduler = null;
        else if (!ReferenceEquals(partition.Scheduler?.Cycle, cycle))
            partition.Scheduler = new LaneScheduler(cycle);
    }

    /// <summary>
    /// Read-ahead (MSG 7: per lane). Without lanes, up to <see cref="ReadAheadPerPartition"/> messages. With lanes, each lane
    /// up to that many: reading goes on while any lane is under its limit (so a deep low backlog does not hide high messages
    /// behind it), up to three times the limit in all.
    /// </summary>
    private static bool CanReadAhead(PartitionState partition)
    {
        if (partition.Scheduler is null)
            return partition.Buffered < ReadAheadPerPartition;
        if (partition.Buffered >= ReadAheadPerPartition * partition.BufferedByLane.Length)
            return false;
        foreach (var count in partition.BufferedByLane)
        {
            if (count < ReadAheadPerPartition)
                return true;
        }

        return false;
    }

    private static void AddBuffered(PartitionState partition, PriorityLane lane, int count)
    {
        partition.Buffered += count;
        partition.BufferedByLane[(int)lane] += count;
    }

    /// <summary>A message to buffer: its lane (from a queue pointer's <c>__lane</c>) and expiry (<c>__ttl.expires-at</c>) read once.</summary>
    private static Pending Pend(PartitionState partition, LogRecord record, int attempts)
    {
        if (partition.Redrive is not null)
            return new Pending(record, attempts, PriorityLane.Normal, null, null);
        var lane = partition.Topic.Queue is not null ? ReservedHeaders.LaneOf(record.Headers) : PriorityLane.Normal;
        return new Pending(record, attempts, lane, ReservedHeaders.ExpiryOf(record.Headers), RequestReply.RpcHeaders.CorrelationOf(record.Headers));
    }

    /// <summary>
    /// MSG 7: the key's head message has expired. It leaves the key's queue (the key's next message is ready at once: an
    /// expired message does not park its key) and waits, pending, for its dead-letter append with reason EXPIRED. Its
    /// attempt count is the delivery attempt it expired at.
    /// </summary>
    private void Expire(PartitionState partition, KeyQueue queue, long now)
    {
        var pending = queue.Messages.First!.Value;
        queue.Messages.RemoveFirst();
        AddBuffered(partition, pending.Lane, -1);
        var offset = pending.Record.Offset;
        partition.Retries.Remove(offset);
        partition.Dirty = true;
        var logEnd = _dlqPartitions.TryGetValue(partition.Topic.Topic.Id, out var dlqPartition) ? LogEndOrUnknown(dlqPartition.Redrive!.Dlq) : -1;
        var cause = new StoredCause(FailureKind.Expired, pending.Attempts + 1, now, null);
        partition.KeylessPending.Add(new Park(pending.Record.Key, null, offset, ParkState.Pending, BrokerIds.New(Time), logEnd, cause) { Record = pending.Record });
        Interlocked.Increment(ref _expired);
        LogExpired(_logger, Name, partition.Id, offset, pending.ExpiresAtMs ?? 0, now);
        MakeReady(partition, queue, front: true);
        Forget(partition, queue);
    }

    /// <summary>
    /// MSG 8: the key's head message is a request its caller cancelled. It is acked without being delivered (its key's next
    /// message is ready at once), and the skip is recorded; the snapshot is written with the next maintenance pass.
    /// </summary>
    private void SkipCancelled(PartitionState partition, KeyQueue queue, Guid correlationId)
    {
        var pending = queue.Messages.First!.Value;
        queue.Messages.RemoveFirst();
        AddBuffered(partition, pending.Lane, -1);
        var offset = pending.Record.Offset;
        partition.Retries.Remove(offset);
        partition.Acks.Ack(offset);
        partition.Dirty = true;
        Interlocked.Increment(ref _skippedCancelled);
        _services.Requests.Skipped(Id, partition.Id, offset, correlationId);
        LogSkippedCancelled(_logger, Name, partition.Id, offset, correlationId);
        MakeReady(partition, queue, front: true);
        Forget(partition, queue);
    }

    /// <summary>Runs the dead-letter pump in the background (after a poll found expired messages); a failure is logged and retried on the next tick.</summary>
    private void StartPump() =>
        _ = Task.Run(async () =>
        {
            try
            {
                await PumpDeadLettersAsync();
            }
            catch (Exception e) when (e is IOException or InvalidOperationException or ObjectDisposedException or LogCorruptionException or OperationCanceledException or Microsoft.EntityFrameworkCore.DbUpdateException)
            {
                LogPumpFailed(_logger, e, Name);
            }
        });

    private static void PromoteDelayed(PartitionState partition, long now)
    {
        if (partition.Delayed.Count == 0)
            return;
        foreach (var queue in partition.Delayed.Where(q => q.NotBeforeMs <= now).OrderBy(q => q.NotBeforeMs).ToList())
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

    private long NowMs() => Time.GetUtcNow().ToUnixTimeMilliseconds();

    private static Result<T, ConsumerError> Gone<T>(string memberId) where T : notnull =>
        Result<T, ConsumerError>.Failure(new ConsumerError(ConsumerErrorCode.MemberGone, $"Member {memberId} left the group, was declared dead or was replaced."));

    private static Result<T, ConsumerError> Stale<T>(GroupDelivery delivery) where T : notnull =>
        Result<T, ConsumerError>.Failure(new ConsumerError(
            ConsumerErrorCode.LeaseExpired,
            $"Delivery {delivery.DeliveryId} (partition {delivery.PartitionId}, offset {delivery.Offset}) is not leased to this member any more."));

    // ---- State ----

    /// <summary>A snapshot to append for a partition, with its version.</summary>
    internal readonly record struct Write(OffsetKey Key, OffsetSnapshot Snapshot, long Version);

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
        public SubscribedTopic Topic { get; set; } = topic;
        public AckState Acks => acks;
        public long Fetch { get; set; } = fetch;
        public Dictionary<byte[], KeyQueue> Keys { get; } = new(ByteKeyComparer.Instance);

        /// <summary>The keys ready to deliver, one list per lane (MSG 7; without lanes every key is in the normal lane).</summary>
        public LinkedList<KeyQueue>[] Ready { get; } = [new(), new(), new()];

        /// <summary>How many buffered messages each lane has (MSG 7).</summary>
        public int[] BufferedByLane { get; } = new int[3];

        /// <summary>The lane scheduler of a queue with lanes; null otherwise (MSG 7).</summary>
        public LaneScheduler? Scheduler { get; set; }
        public List<KeyQueue> Delayed { get; } = [];
        public int Buffered { get; set; }
        public Dictionary<long, InFlight> InFlight { get; } = [];
        public string? Owner { get; set; }
        public string? Incoming { get; set; }
        public long RevokedAtMs { get; set; }
        public string? LastOwner { get; set; }
        public long Version { get; set; }
        public bool Finished { get; set; }

        /// <summary>True while a rewind (MSG 6) resets the partition: nothing is delivered from it and its state is not written.</summary>
        public bool Paused { get; set; }

        /// <summary>The failed attempts of unacked messages (saved).</summary>
        public Dictionary<long, int> Retries { get; } = [];

        /// <summary>The parked keys, own and carried over (saved).</summary>
        public Dictionary<byte[], Park> Parks { get; } = new(ByteKeyComparer.Instance);

        /// <summary>Keyless records given up on whose dead-letter append is not confirmed yet (saved).</summary>
        public List<Park> KeylessPending { get; } = [];

        /// <summary>How many held messages of parked keys were skipped while reading (not saved: counted again while reading).</summary>
        public int Held { get; set; }

        /// <summary>True when the state changed since the last snapshot write.</summary>
        public bool Dirty { get; set; }

        /// <summary>Set for the partition of a dead-letter queue; null for a source partition.</summary>
        public RedriveState? Redrive { get; init; }

        public byte RecordType => Redrive is null ? OffsetRecord.PartitionStateType : OffsetRecord.RedriveStateType;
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

    /// <summary>
    /// A buffered message: its failed attempts so far, (MSG 7) its lane and its expiry (null: none), and (MSG 8) its correlation
    /// id when it is a request (null: it is not).
    /// </summary>
    private readonly record struct Pending(LogRecord Record, int Attempts, PriorityLane Lane, long? ExpiresAtMs, Guid? CorrelationId);

    private sealed class InFlight(long deliveryId, MemberState member, KeyQueue key, LogRecord record, int attempt, long leaseExpiresMs)
    {
        public long DeliveryId => deliveryId;
        public MemberState Member => member;
        public KeyQueue Key => key;
        public LogRecord Record => record;
        public int Attempt => attempt;
        public long LeaseExpiresMs { get; set; } = leaseExpiresMs;

        /// <summary>The dead letter, when this is a redriven delivery from a DLQ partition.</summary>
        public DecodedDeadLetter? Letter { get; set; }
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

    [LoggerMessage(Level = LogLevel.Debug, Message = "Group {Group}: partition {PartitionId} offset {Offset} failed attempt {Failed} of {Max} ({Kind}); delivered again in {WaitMs} ms.")]
    private static partial void LogRetry(ILogger logger, string group, Guid partitionId, long offset, int failed, int max, FailureKind kind, long waitMs);

    [LoggerMessage(Level = LogLevel.Information, Message = "Group {Group}: partition {PartitionId} offset {Offset} expired (at {ExpiresAtMs}, now {NowMs}); it goes to the dead-letter queue with reason EXPIRED.")]
    private static partial void LogExpired(ILogger logger, string group, Guid partitionId, long offset, long expiresAtMs, long nowMs);

    [LoggerMessage(Level = LogLevel.Information, Message = "Group {Group}: partition {PartitionId} offset {Offset} is request {CorrelationId}, which its caller cancelled; it was skipped, not delivered.")]
    private static partial void LogSkippedCancelled(ILogger logger, string group, Guid partitionId, long offset, Guid correlationId);

    [LoggerMessage(Level = LogLevel.Warning, Message = "Group {Group}: the dead-letter pump failed; the coordinator's next tick tries again.")]
    private static partial void LogPumpFailed(ILogger logger, Exception exception, string group);

    [LoggerMessage(Level = LogLevel.Information, Message = "Group {Group}: sealed partition {PartitionId} is fully acked (committed offset {Committed}); its children can be assigned.")]
    private static partial void LogFinished(ILogger logger, string group, Guid partitionId, long committed);
}
