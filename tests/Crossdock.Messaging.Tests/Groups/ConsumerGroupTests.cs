using System.Text;
using Crossdock.Messaging.Groups;
using Crossdock.Messaging.Groups.Offsets;
using Crossdock.Messaging.Storage;
using Microsoft.Extensions.Time.Testing;
using static Crossdock.Messaging.Tests.TopicTestKit;

namespace Crossdock.Messaging.Tests.Groups;

/// <summary>
/// Consumer groups on a FakeTimeProvider: delivery by key, acks, leases, nacks, membership and restarts. Retry waits have no
/// jitter (a wait of 0), so a failed message is delivered again at once, as in MSG 4; MSG 5's retry tests cover the backoff.
/// </summary>
public sealed class ConsumerGroupTests : IAsyncLifetime
{
    private readonly FakeTimeProvider _time = new(GroupTestKit.Start);
    private MessagingTestHost _host = null!;

    public async Task InitializeAsync() => _host = await StartAsync();

    public async Task DisposeAsync() => await _host.DisposeAsync();

    private Task<MessagingTestHost> StartAsync(MessagingTestHost? reuse = null) =>
        MessagingTestHost.StartAsync(new MessagingTestHostOptions { Time = _time, Jitter = FixedJitter.None, BackgroundServices = false, Reuse = reuse });

    private static AppendRecord Keyed(string key, int sequence) =>
        new(Encoding.UTF8.GetBytes(key), Encoding.UTF8.GetBytes($"{key}:{sequence}"));

    // ---- Done when: one slow key does not hold back 999 fast keys ----

    [Fact]
    public async Task A_slow_key_holds_back_only_itself_and_every_key_stays_in_order()
    {
        const int perKey = 5;
        const long slowMs = 5_000;
        await _host.CreateTopicAsync("hol", 1);
        await _host.CreateGroupAsync("workers", topics: ["hol"]);
        var records = new List<AppendRecord>();
        for (var seq = 0; seq < perKey; seq++)
        {
            records.Add(Message(0, seq)); // key-0000: the slow key
            for (var k = 1; k <= 999; k++)
                records.Add(Message(k, seq));
        }

        await _host.PublishAsync("hol", records);
        var member = await _host.JoinAsync("workers");

        // Each message of the slow key takes 5 s; every other message is done at once. The clock moves 100 ms per round.
        var processed = new List<GroupDelivery>();
        var busy = new List<(long DoneAtMs, GroupDelivery Delivery)>();
        long? fastDoneAtMs = null;
        long elapsed = 0;
        while (processed.Count < records.Count)
        {
            var finished = busy.Where(b => b.DoneAtMs <= elapsed).Select(b => b.Delivery).ToList();
            busy.RemoveAll(b => b.DoneAtMs <= elapsed);
            var done = new List<GroupDelivery>(finished);
            foreach (var delivery in member.PollOk())
            {
                if (delivery.KeyText() == Key(0))
                    busy.Add((elapsed + slowMs, delivery));
                else
                    done.Add(delivery);
            }

            processed.AddRange(done);
            await member.AckOkAsync(done);
            if (fastDoneAtMs is null && processed.Count(d => d.KeyText() != Key(0)) == 999 * perKey)
                fastDoneAtMs = elapsed;
            Assert.True(elapsed < 60_000, $"only {processed.Count} of {records.Count} processed after 60 s");
            _time.Advance(TimeSpan.FromMilliseconds(100));
            elapsed += 100;
        }

        // The fast keys finished before the slow key's first message did; the slow key took 5 × 5 s.
        Assert.NotNull(fastDoneAtMs);
        Assert.True(fastDoneAtMs < slowMs, $"the fast keys finished at {fastDoneAtMs} ms");
        Assert.True(elapsed >= perKey * slowMs);
        GroupTestKit.AssertPerKeyOrder(processed, perKey);
        Assert.Equal(records.Count, processed.Select(d => d.Offset).Distinct().Count());
    }

    [Fact]
    public async Task A_member_has_at_most_MaxKeysInFlight_keys_leased_and_one_message_per_key()
    {
        await _host.CreateTopicAsync("limit", 1);
        await _host.CreateGroupAsync("g", ConsumerGroupSettings.Default with { MaxKeysInFlight = 3 }, topics: ["limit"]);
        await _host.PublishAsync("limit", [.. Enumerable.Range(0, 5).SelectMany(k => new[] { Message(k, 0), Message(k, 1) })]);
        var member = await _host.JoinAsync("g");

        var first = member.PollOk();

        Assert.Equal(3, first.Count);
        Assert.Equal(3, first.Select(d => d.KeyText()).Distinct().Count());
        Assert.Empty(member.PollOk());
        await member.AckOkAsync([first[0]]);
        var next = Assert.Single(member.PollOk());
        Assert.DoesNotContain(next.KeyText(), first.Skip(1).Select(d => d.KeyText())); // never a second message of a key in flight
    }

    // ---- Acks, leases and nacks ----

    [Fact]
    public async Task An_unacked_message_is_redelivered_after_the_visibility_timeout_and_the_stale_delivery_is_refused()
    {
        await _host.CreateTopicAsync("vis", 1);
        await _host.CreateGroupAsync("g", topics: ["vis"]);
        await _host.PublishAsync("vis", [Message(1, 0), Message(1, 1)]);
        var member = await _host.JoinAsync("g");

        var first = Assert.Single(member.PollOk());
        _time.Advance(TimeSpan.FromSeconds(29));
        Assert.Empty(member.PollOk());
        _time.Advance(TimeSpan.FromSeconds(1));
        var again = Assert.Single(member.PollOk());

        Assert.Equal((first.Offset, 2), (again.Offset, again.Attempt));
        Assert.Equal(ConsumerErrorCode.LeaseExpired, (await member.AckAsync(first)).Error.Code);
        await member.AckOkAsync([again]);
        Assert.Equal(1, Parse(Assert.Single(member.PollOk()).Message).Sequence);
    }

    [Fact]
    public async Task An_extended_lease_is_not_redelivered()
    {
        await _host.CreateTopicAsync("lease", 1);
        await _host.CreateGroupAsync("g", topics: ["lease"]);
        await _host.PublishAsync("lease", [Message(1, 0)]);
        var member = await _host.JoinAsync("g");

        var delivery = Assert.Single(member.PollOk());
        _time.Advance(TimeSpan.FromSeconds(20));
        var extended = member.ExtendLease(delivery, TimeSpan.FromSeconds(60));
        _time.Advance(TimeSpan.FromSeconds(50));

        Assert.Equal(GroupTestKit.Start.AddSeconds(80), extended.Value);
        Assert.Empty(member.PollOk());
        await member.AckOkAsync([delivery]);
        _time.Advance(TimeSpan.FromSeconds(60));
        Assert.Empty(member.PollOk());
    }

    [Fact]
    public async Task A_nack_redelivers_after_the_backoff_or_after_its_own_delay_and_the_key_waits_for_it()
    {
        await _host.CreateTopicAsync("nack", 1);
        await _host.CreateGroupAsync("g", topics: ["nack"]);
        await _host.PublishAsync("nack", [Message(1, 0), Message(1, 1), Message(2, 0)]);
        var member = await _host.JoinAsync("g");

        var batch = member.PollOk();
        var key1 = batch.Single(d => d.KeyText() == Key(1));
        Assert.True((await member.NackAsync(key1)).IsSuccess);
        var now = Assert.Single(member.PollOk());
        Assert.Equal((key1.Offset, 2), (now.Offset, now.Attempt));

        Assert.True((await member.NackAsync(now, TimeSpan.FromSeconds(10))).IsSuccess);
        _time.Advance(TimeSpan.FromSeconds(9));
        Assert.Empty(member.PollOk()); // key 1's later message waits too
        _time.Advance(TimeSpan.FromSeconds(1));
        var later = Assert.Single(member.PollOk());
        Assert.Equal((key1.Offset, 3), (later.Offset, later.Attempt));
        Assert.Equal(ConsumerErrorCode.InvalidDuration, (await member.NackAsync(later, TimeSpan.FromSeconds(-1))).Error.Code);
    }

    [Fact]
    public async Task After_a_restart_only_unacked_messages_are_redelivered_and_no_acked_one_is()
    {
        await _host.CreateTopicAsync("restart", 2);
        await _host.CreateGroupAsync("g", topics: ["restart"]);
        await _host.PublishAsync("restart", [.. Enumerable.Range(0, 200).Select(i => Message(i, 0))]);
        var member = await _host.JoinAsync("g");
        var delivered = member.PollOk();
        Assert.Equal(200, delivered.Count);
        var acked = delivered.Where((_, i) => i % 3 != 0).ToList(); // leaves holes above the committed offsets
        await member.AckOkAsync(acked);

        var store = _host.Get<OffsetsStore>();
        var group = member.GroupId;
        Assert.Contains(delivered.Select(d => d.PartitionId).Distinct(), p => store.Get(new OffsetKey(group, p))!.Acked.Count > 0);

        await _host.StopAsync();
        var restarted = await StartAsync(_host);
        try
        {
            var after = await restarted.JoinAsync("g");
            var redelivered = await after.DrainAsync();

            var unacked = delivered.Except(acked).Select(d => (d.PartitionId, d.Offset)).Order().ToList();
            Assert.Equal(unacked, redelivered.Select(d => (d.PartitionId, d.Offset)).Order().ToList());
            Assert.Empty(redelivered.Select(d => (d.PartitionId, d.Offset)).Intersect(acked.Select(d => (d.PartitionId, d.Offset))));
        }
        finally
        {
            await restarted.StopAsync();
        }
    }

    // ---- Membership ----

    [Fact]
    public async Task Killing_a_member_mid_batch_redelivers_exactly_its_unacked_messages_to_another_member()
    {
        await _host.CreateTopicAsync("kill", 1);
        await _host.CreateGroupAsync("g", topics: ["kill"]);
        await _host.PublishAsync("kill", [.. Enumerable.Range(0, 100).Select(i => Message(i, 0))]);
        var doomed = await _host.JoinAsync("g");
        var survivor = await _host.JoinAsync("g");

        var batch = doomed.PollOk();
        Assert.Equal(100, batch.Count);
        var acked = batch.Take(37).ToList();
        await doomed.AckOkAsync(acked);
        Assert.Empty(survivor.PollOk()); // one partition: the survivor has none yet

        // The doomed member makes no more calls. Its leases expire at 30 s, and at 45 s it is declared dead.
        for (var s = 0; s < 45; s++)
        {
            _time.Advance(TimeSpan.FromSeconds(1));
            survivor.Heartbeat();
            _host.Get<GroupCoordinator>().Running.Single().Tick();
        }

        var redelivered = await survivor.DrainAsync();

        Assert.Equal(batch.Skip(37).Select(d => d.Offset).Order(), redelivered.Select(d => d.Offset).Order());
        Assert.All(redelivered, d => Assert.Equal(2, d.Attempt));
        Assert.Equal(ConsumerErrorCode.MemberGone, doomed.Poll().Error.Code);
    }

    [Fact]
    public async Task A_graceful_leave_rebalances_at_once()
    {
        await _host.CreateTopicAsync("leave", 4);
        await _host.CreateGroupAsync("g", topics: ["leave"]);
        var a = await _host.JoinAsync("g");
        var b = await _host.JoinAsync("g");
        Assert.Equal(2, a.Assignment().Value.Owned.Count);

        Assert.True(a.Leave());

        Assert.Equal(4, b.Assignment().Value.Owned.Count);
        Assert.Equal(ConsumerErrorCode.MemberGone, a.Assignment().Error.Code);
    }

    [Fact]
    public async Task A_static_member_that_restarts_within_the_session_timeout_keeps_its_partitions()
    {
        await _host.CreateTopicAsync("static", 4);
        await _host.CreateGroupAsync("g", topics: ["static"]);
        await _host.PublishAsync("static", [.. Enumerable.Range(0, 40).Select(i => Message(i, 0))]);
        var other = await _host.JoinAsync("g");
        var before = await _host.JoinAsync("g", instanceId: "picker-1");
        var owned = before.Assignment().Value;
        var otherOwned = other.Assignment().Value;
        var leased = before.PollOk();
        Assert.NotEmpty(leased);
        var handoffs = _host.Get<GroupCoordinator>().Running.Single().Handoffs.Count;

        _time.Advance(TimeSpan.FromSeconds(20)); // the process restarts; well within the 45 s session timeout
        other.Heartbeat();
        var after = await _host.JoinAsync("g", instanceId: "picker-1");

        Assert.Equal(owned.Owned.Concat(owned.Revoking).Concat(owned.Incoming).Order(), after.Assignment().Value.Owned);
        Assert.Equal(otherOwned.Owned, other.Assignment().Value.Owned);
        Assert.Equal(handoffs, _host.Get<GroupCoordinator>().Running.Single().Handoffs.Count);
        Assert.Equal(ConsumerErrorCode.MemberGone, before.Poll().Error.Code);
        // The old incarnation's leased messages go to the new one at once.
        Assert.Equal(leased.Select(d => d.Offset).Order(), after.PollOk().Where(d => leased.Any(l => l.PartitionId == d.PartitionId && l.Offset == d.Offset)).Select(d => d.Offset).Order());
    }

    [Fact]
    public async Task A_group_with_live_members_cannot_be_deleted_and_a_deleted_group_leaves_tombstones()
    {
        await _host.CreateTopicAsync("del", 1);
        var group = await _host.CreateGroupAsync("g", topics: ["del"]);
        await _host.PublishAsync("del", [Message(1, 0)]);
        var member = await _host.JoinAsync("g");
        await member.AckOkAsync(member.PollOk());
        var store = _host.Get<OffsetsStore>();
        Assert.NotEmpty(store.KeysOf(group.Id));

        Assert.Equal(GroupErrorCode.GroupNotEmpty, (await _host.GroupAsync(c => c.HandleAsync(new DeleteGroup("g")))).Error.Code);
        member.Leave();
        Assert.True((await _host.GroupAsync(c => c.HandleAsync(new DeleteGroup("g")))).IsSuccess);

        Assert.Empty(store.KeysOf(group.Id));
        var log = (await _host.TopicAsync(OffsetsStore.TopicName)).Handles.Single().Log!;
        var last = log.Read(log.LogEndOffset - 1).Value.Records[^1];
        Assert.Null(last.Value);
        Assert.Equal(new OffsetKey(group.Id, (await _host.TopicAsync("del")).Layout.Active[0].Id), OffsetRecord.DecodeKey(last.Key));
        Assert.Equal(ConsumerErrorCode.GroupNotFound, (await _host.Get<GroupCoordinator>().JoinAsync("g")).Error.Code);
    }

    [Fact]
    public async Task The_offsets_topic_is_an_internal_compacted_topic_with_100_MiB_segments()
    {
        await _host.CreateTopicAsync("cfg", 1);
        await _host.CreateGroupAsync("g", topics: ["cfg"]);
        await _host.PublishAsync("cfg", [Message(1, 0)]);
        var member = await _host.JoinAsync("g");
        await member.AckOkAsync(member.PollOk());

        var topic = await _host.TopicAsync("__consumer_offsets");
        Assert.Equal(CleanupPolicy.Compact, topic.Definition.Config.CleanupPolicy);
        Assert.Equal(100 * 1024 * 1024, topic.Definition.Config.SegmentBytes);
        Assert.Single(topic.Layout.Active);
        Assert.Null(topic.Definition.Autoscale);
    }
}
