using Crossdock.Contracts;
using Crossdock.Messaging.Groups;
using Crossdock.Messaging.Groups.DeadLetters;
using Crossdock.Messaging.Groups.Offsets;
using Crossdock.Messaging.Groups.Replay;
using Crossdock.Messaging.Storage;
using Microsoft.Extensions.Time.Testing;
using static Crossdock.Messaging.Tests.Groups.DeadLetterTestKit;
using static Crossdock.Messaging.Tests.TopicTestKit;

namespace Crossdock.Messaging.Tests.Groups;

/// <summary>
/// MSG 6 rewind through the RewindGroup command (and, for refusals, the group runtime): to offsets, earliest, latest and a
/// time; cooperative for live members; across splits and merges; and the MSG 5 state it resets.
/// </summary>
public sealed class RewindTests : IAsyncLifetime
{
    private readonly FakeTimeProvider _time = new(GroupTestKit.Start);
    private readonly List<MessagingTestHost> _hosts = [];
    private MessagingTestHost _host = null!;

    public async Task InitializeAsync() => _host = await StartAsync();

    public async Task DisposeAsync()
    {
        for (var i = _hosts.Count - 1; i >= 0; i--)
            await _hosts[i].DisposeAsync();
    }

    private async Task<MessagingTestHost> StartAsync(MessagingTestHost? reuse = null)
    {
        var host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { Time = _time, Jitter = FixedJitter.None, BackgroundServices = false, Reuse = reuse });
        _hosts.Add(host);
        return host;
    }

    private GroupCoordinator Coordinator => _host.Get<GroupCoordinator>();

    /// <summary>Rewinds through the command (audited, with its marker), as an operator would.</summary>
    private async Task<RewindOutcome> RewindAsync(string group, string topic, RewindTo to) => (await _host.RewindOkAsync(group, topic, to)).Outcome;

    /// <summary>Publishes one message per key 0..keys-1 for each sequence, one record per publish, 1 s apart on the clock.</summary>
    private async Task PublishTimedAsync(string topic, int keys, int fromSequence, int sequences)
    {
        for (var seq = fromSequence; seq < fromSequence + sequences; seq++)
        {
            for (var k = 0; k < keys; k++)
            {
                await _host.PublishAsync(topic, [Message(k, seq)]);
                _time.Advance(TimeSpan.FromSeconds(1));
            }
        }
    }

    // ---- Done when: a rewind to a time reprocesses exactly the messages at or after it ----

    [Fact]
    public async Task Done_when_a_group_rewound_to_a_time_reprocesses_exactly_the_messages_stamped_at_or_after_it()
    {
        await _host.CreateTopicAsync("orders", 2);
        await _host.CreateGroupAsync("pickers", topics: ["orders"]);
        await PublishTimedAsync("orders", keys: 10, fromSequence: 0, sequences: 10); // 100 messages, 1 s apart
        var rewindTo = _time.GetUtcNow().AddSeconds(-40); // the last 40 messages are stamped at or after it
        // Stragglers: producers set timestamps, so these are later in the log but stamped before the rewind time.
        await _host.PublishAsync("orders", [Message(0, 10) with { Timestamp = rewindTo.AddSeconds(-30).ToUnixTimeMilliseconds() }]);
        await _host.PublishAsync("orders", [Message(1, 10) with { Timestamp = rewindTo.AddMilliseconds(-1).ToUnixTimeMilliseconds() }]);
        var member = await _host.JoinAsync("pickers");
        var first = await member.DrainAsync();
        Assert.Equal(102, first.Count);

        var outcome = await RewindAsync("pickers", "orders", new RewindTo.Time(rewindTo));
        var again = await member.DrainAsync();

        var expected = first.Where(d => d.Message.Timestamp >= rewindTo.ToUnixTimeMilliseconds()).Select(d => (d.PartitionId, d.Offset)).Order().ToList();
        Assert.Equal(40, expected.Count);
        Assert.Equal(expected, again.Select(d => (d.PartitionId, d.Offset)).Order().ToList());
        Assert.DoesNotContain(again, d => d.Message.Timestamp < rewindTo.ToUnixTimeMilliseconds());
        Assert.Equal(2, outcome.Partitions.Sum(p => p.StragglersSkipped));
        foreach (var key in again.GroupBy(d => d.KeyText()))
            Assert.Equal(key.Select(d => Parse(d.Message).Sequence).Order(), key.Select(d => Parse(d.Message).Sequence)); // each key in order
    }

    [Fact]
    public async Task A_straggler_stamped_before_the_time_that_was_not_processed_yet_is_still_delivered_once()
    {
        await _host.CreateTopicAsync("late", 1);
        await _host.CreateGroupAsync("g", topics: ["late"]);
        await PublishTimedAsync("late", keys: 1, fromSequence: 0, sequences: 10);
        var rewindTo = _time.GetUtcNow().AddSeconds(-5);
        var member = await _host.JoinAsync("g");
        Assert.Equal(10, (await member.DrainAsync()).Count);
        // Arrives after the group read everything, stamped before the rewind time: it was never processed.
        await _host.PublishAsync("late", [Message(1, 0) with { Timestamp = rewindTo.AddSeconds(-60).ToUnixTimeMilliseconds() }]);

        await RewindAsync("g", "late", new RewindTo.Time(rewindTo));
        var again = await member.DrainAsync();

        Assert.Equal([5L, 6, 7, 8, 9, 10], again.Select(d => d.Offset).Order());
    }

    [Fact]
    public async Task A_rewind_to_a_time_in_the_active_segment_starts_there()
    {
        await _host.CreateTopicAsync("active", 1, SmallSegments(4 * 1024));
        await _host.CreateGroupAsync("g", topics: ["active"]);
        await PublishTimedAsync("active", keys: 1, fromSequence: 0, sequences: 200);
        var log = (await _host.TopicAsync("active")).Handles.Single().Log!;
        Assert.True(log.Segments.Count > 3);
        var target = log.LogEndOffset - 3; // in the active segment
        var at = log.Read(target).Value.Records[0].Timestamp;
        var member = await _host.JoinAsync("g");
        await member.DrainAsync();

        var outcome = await RewindAsync("g", "active", new RewindTo.Time(DateTimeOffset.FromUnixTimeMilliseconds(at)));
        var again = await member.DrainAsync();

        Assert.Equal(target, Assert.Single(outcome.Partitions).ToOffset);
        Assert.Equal([target, target + 1, target + 2], again.Select(d => d.Offset));
    }

    // ---- Earliest, latest, offsets ----

    [Fact]
    public async Task A_rewind_to_earliest_reprocesses_everything_and_to_latest_skips_what_is_not_processed_yet()
    {
        await _host.CreateTopicAsync("all", 2);
        await _host.CreateGroupAsync("g", topics: ["all"]);
        await _host.PublishAsync("all", [.. Enumerable.Range(0, 50).Select(k => Message(k, 0))]);
        var member = await _host.JoinAsync("g");
        Assert.Equal(50, (await member.DrainAsync()).Count);

        await RewindAsync("g", "all", new RewindTo.Earliest());
        Assert.Equal(50, (await member.DrainAsync()).Count);

        await _host.PublishAsync("all", [.. Enumerable.Range(0, 30).Select(k => Message(k, 1))]);
        await RewindAsync("g", "all", new RewindTo.Latest());
        Assert.Empty(await member.DrainAsync());
        await _host.PublishAsync("all", [Message(7, 2)]);
        Assert.Equal("key-0007:2", Assert.Single(await member.DrainAsync()).Text());
    }

    [Fact]
    public async Task A_rewind_to_offsets_resets_only_the_named_partitions()
    {
        await _host.CreateTopicAsync("some", 2);
        await _host.CreateGroupAsync("g", topics: ["some"]);
        await _host.PublishAsync("some", [.. Enumerable.Range(0, 60).Select(k => Message(k, 0))]);
        var member = await _host.JoinAsync("g");
        var first = await member.DrainAsync();
        var topic = await _host.TopicAsync("some");
        var (p0, p1) = (topic.Layout.Active[0].Id, topic.Layout.Active[1].Id);

        await RewindAsync("g", "some", new RewindTo.Offsets([new PartitionOffset(p0, 5)]));
        var again = await member.DrainAsync();

        Assert.All(again, d => Assert.Equal(p0, d.PartitionId));
        Assert.Equal(first.Where(d => d.PartitionId == p0 && d.Offset >= 5).Select(d => d.Offset).Order(), again.Select(d => d.Offset).Order());
        Assert.Equal(topic.Handle(p1)!.Log!.LogEndOffset, _host.Get<OffsetsStore>().Get(new OffsetKey(member.GroupId, p1))!.Committed);
    }

    [Fact]
    public async Task Bad_targets_are_refused_with_typed_errors_and_change_nothing()
    {
        await _host.CreateTopicAsync("bad", 1);
        await _host.CreateTopicAsync("other", 1);
        await _host.CreateGroupAsync("g", topics: ["bad"]);
        await _host.PublishAsync("bad", [Message(1, 0), Message(1, 1)]);
        var topic = await _host.TopicAsync("bad");
        var partition = topic.Layout.Active[0].Id;
        var foreign = (await _host.TopicAsync("other")).Layout.Active[0].Id;

        Assert.Equal(RewindPositionError.OffsetOutOfRange, RewindPositions.Resolve(topic, new RewindTo.Offsets([new PartitionOffset(partition, 3)])).Error.Code);
        Assert.Equal(RewindPositionError.OffsetOutOfRange, RewindPositions.Resolve(topic, new RewindTo.Offsets([new PartitionOffset(partition, -1)])).Error.Code);
        Assert.Equal(RewindPositionError.PartitionNotFound, RewindPositions.Resolve(topic, new RewindTo.Offsets([new PartitionOffset(foreign, 0)])).Error.Code);
        Assert.Equal(RewindPositionError.NoPartitions, RewindPositions.Resolve(topic, new RewindTo.Offsets([])).Error.Code);
        Assert.Equal(RewindPositionError.DuplicatePartition,
            RewindPositions.Resolve(topic, new RewindTo.Offsets([new PartitionOffset(partition, 0), new PartitionOffset(partition, 1)])).Error.Code);

        var runtime = (await Coordinator.StartAsync("g"))!;
        Assert.Equal(RewindFailure.UnknownPartition, (await runtime.RewindAsync([new RewindTarget(foreign, 0)])).Error.Code);
        Assert.Equal(RewindFailure.DuplicatePartition, (await runtime.RewindAsync([new RewindTarget(partition, 0), new RewindTarget(partition, 1)])).Error.Code);
        var member = await _host.JoinAsync("g");
        Assert.Equal(2, (await member.DrainAsync()).Count);
    }

    // ---- Live groups: cooperative ----

    [Fact]
    public async Task A_live_rewind_pauses_only_the_rewound_partition_revokes_its_leases_and_the_others_keep_flowing()
    {
        await _host.CreateTopicAsync("live", 2);
        await _host.CreateGroupAsync("g", topics: ["live"]);
        await _host.PublishAsync("live", [.. Enumerable.Range(0, 40).Select(k => Message(k, 0))]);
        var member = await _host.JoinAsync("g");
        var topic = await _host.TopicAsync("live");
        var (rewound, other) = (topic.Layout.Active[0].Id, topic.Layout.Active[1].Id);
        var leased = member.PollOk();
        Assert.Equal(2, leased.Select(d => d.PartitionId).Distinct().Count());
        var otherLeased = leased.Where(d => d.PartitionId == other).ToList();
        var rewoundLeased = leased.Where(d => d.PartitionId == rewound).ToList();
        await member.AckOkAsync([.. rewoundLeased.Take(3)]);

        await RewindAsync("g", "live", new RewindTo.Offsets([new PartitionOffset(rewound, 0)]));

        // The other partition's leases are untouched: they ack, and it keeps delivering.
        await member.AckOkAsync(otherLeased);
        // The rewound partition's leases were revoked: acking one is refused as stale, and it is delivered again.
        Assert.Equal(ConsumerErrorCode.LeaseExpired, (await member.AckAsync(rewoundLeased[^1])).Error.Code);
        var after = await member.DrainAsync();
        Assert.Equal(rewoundLeased.Select(d => d.Offset).Order(), after.Where(d => d.PartitionId == rewound).Select(d => d.Offset).Order());
        Assert.DoesNotContain(after, d => d.PartitionId == other);
    }

    [Fact]
    public async Task A_rewind_survives_a_restart_as_written()
    {
        await _host.CreateTopicAsync("durable", 1);
        await _host.CreateGroupAsync("g", topics: ["durable"]);
        await PublishTimedAsync("durable", keys: 2, fromSequence: 0, sequences: 10);
        var rewindTo = _time.GetUtcNow().AddSeconds(-6);
        await _host.PublishAsync("durable", [Message(0, 10) with { Timestamp = rewindTo.AddSeconds(-100).ToUnixTimeMilliseconds() }]);
        var member = await _host.JoinAsync("g");
        Assert.Equal(21, (await member.DrainAsync()).Count);
        await RewindAsync("g", "durable", new RewindTo.Time(rewindTo));
        member.Leave();

        await _host.StopAsync();
        _host = await StartAsync(_hosts[0]);
        var again = await (await _host.JoinAsync("g")).DrainAsync();

        Assert.Equal([14L, 15, 16, 17, 18, 19], again.Select(d => d.Offset));
    }

    [Fact]
    public async Task Every_snapshot_of_a_rewind_is_appended_in_one_record_batch()
    {
        await _host.CreateTopicAsync("atomic", 3);
        await _host.CreateGroupAsync("g", topics: ["atomic"]);
        await _host.PublishAsync("atomic", [.. Enumerable.Range(0, 60).Select(k => Message(k, 0))]);
        var member = await _host.JoinAsync("g");
        await member.DrainAsync();
        var log = (await _host.TopicAsync(OffsetsStore.TopicName)).Handles.Single().Log!;
        var before = log.LogEndOffset;

        await RewindAsync("g", "atomic", new RewindTo.Earliest());

        // The three snapshots and the rewind's marker share one batch; the marker's tombstone follows once it is audited.
        var batches = log.ActiveSegment.BatchHeaders().Select(b => b.Header).Where(h => h.BaseOffset >= before).ToList();
        Assert.Equal([4, 1], batches.Select(h => h.RecordCount));
        Assert.Equal(before, batches[0].BaseOffset);
        Assert.Equal(before + 5, log.LogEndOffset);
    }

    // ---- Lineage: splits and merges ----

    [Fact]
    public async Task A_rewind_to_before_a_split_replays_the_parent_then_the_children_with_per_key_order()
    {
        await _host.CreateTopicAsync("split", 1);
        await _host.CreateGroupAsync("g", topics: ["split"]);
        await _host.PublishAsync("split", [.. Enumerable.Range(0, 2).SelectMany(seq => Enumerable.Range(0, 100).Select(k => Message(k, seq)))]);
        var member = await _host.JoinAsync("g");
        Assert.Equal(200, (await member.DrainAsync()).Count);
        var parent = (await _host.TopicAsync("split")).Layout.Active[0].Id;
        Assert.True((await _host.SplitAsync("split", parent)).IsSuccess);
        await _host.PublishAsync("split", [.. Enumerable.Range(2, 2).SelectMany(seq => Enumerable.Range(0, 100).Select(k => Message(k, seq)))]);
        Assert.Equal(200, (await member.DrainAsync()).Count);

        var outcome = await RewindAsync("g", "split", new RewindTo.Earliest());
        var again = await member.DrainAsync();

        Assert.Equal(3, outcome.Partitions.Count); // the parent and both children
        Assert.Equal(400, again.Count);
        GroupTestKit.AssertPerKeyOrder(again, 4);
        var firstChild = again.FindIndex(d => d.PartitionId != parent);
        Assert.Equal(200, firstChild); // the parent first, all of it
    }

    [Fact]
    public async Task A_rewind_of_the_parent_alone_makes_the_children_wait_for_it()
    {
        await _host.CreateTopicAsync("parent", 1);
        await _host.CreateGroupAsync("g", topics: ["parent"]);
        await _host.PublishAsync("parent", [.. Enumerable.Range(0, 50).Select(k => Message(k, 0))]);
        var member = await _host.JoinAsync("g");
        await member.DrainAsync();
        var parent = (await _host.TopicAsync("parent")).Layout.Active[0].Id;
        Assert.True((await _host.SplitAsync("parent", parent)).IsSuccess);
        await member.DrainAsync();

        var outcome = await RewindAsync("g", "parent", new RewindTo.Offsets([new PartitionOffset(parent, 40)]));
        await _host.PublishAsync("parent", [.. Enumerable.Range(0, 50).Select(k => Message(k, 1))]);
        var again = await member.DrainAsync();

        Assert.Equal(2, outcome.Waiting.Count);
        Assert.Equal(60, again.Count);
        Assert.All(again.Take(10), d => Assert.Equal(parent, d.PartitionId));
        Assert.All(again.Skip(10), d => Assert.NotEqual(parent, d.PartitionId));
    }

    [Fact]
    public async Task A_rewind_to_before_a_merge_replays_both_parents_then_the_child_with_per_key_order()
    {
        await _host.CreateTopicAsync("merge", 2);
        await _host.CreateGroupAsync("g", topics: ["merge"]);
        await _host.PublishAsync("merge", [.. Enumerable.Range(0, 2).SelectMany(seq => Enumerable.Range(0, 100).Select(k => Message(k, seq)))]);
        var member = await _host.JoinAsync("g");
        await member.DrainAsync();
        var topic = await _host.TopicAsync("merge");
        var (left, right) = (topic.Layout.Active[0].Id, topic.Layout.Active[1].Id);
        var merged = await _host.MergeAsync("merge", left, right);
        Assert.True(merged.IsSuccess);
        var child = merged.Value.Created.Single().Id;
        await _host.PublishAsync("merge", [.. Enumerable.Range(2, 2).SelectMany(seq => Enumerable.Range(0, 100).Select(k => Message(k, seq)))]);
        await member.DrainAsync();

        await RewindAsync("g", "merge", new RewindTo.Earliest());
        var again = await member.DrainAsync();

        Assert.Equal(400, again.Count);
        GroupTestKit.AssertPerKeyOrder(again, 4);
        Assert.All(again.Take(200), d => Assert.NotEqual(child, d.PartitionId));
        Assert.All(again.Skip(200), d => Assert.Equal(child, d.PartitionId));
    }

    // ---- MSG 5 state ----

    [Fact]
    public async Task A_rewind_clears_the_retries_and_parks_of_what_it_replays_and_supersedes_their_open_dead_letters()
    {
        await _host.CreateTopicAsync("poison", 1);
        await _host.CreateGroupAsync("g", topics: ["poison"]);
        await _host.PublishAsync("poison", [Message(0, 0), Message(0, 1), Message(1, 0), Message(2, 0)]);
        var member = await _host.JoinAsync("g");
        // Key 0's first message fails five times: dead-lettered, key 0 parked. Key 2's message fails once (a retry count).
        var failedOnce = false;
        for (var round = 0; round < 20; round++)
        {
            foreach (var delivery in member.PollOk())
            {
                if (delivery.KeyText() == Key(0) || (delivery.KeyText() == Key(2) && !failedOnce))
                {
                    failedOnce |= delivery.KeyText() == Key(2);
                    Assert.True((await member.NackAsync(delivery, TimeSpan.Zero, "bad")).IsSuccess);
                }
                else
                {
                    await member.AckOkAsync([delivery]);
                }
            }
        }

        var runtime = Coordinator.Running.Single();
        var letter = Assert.Single(await _host.LettersAsync("g", "poison"));
        Assert.Single(runtime.Parked);

        var outcome = await RewindAsync("g", "poison", new RewindTo.Earliest());

        Assert.Equal(letter.Id, Assert.Single(outcome.Superseded).DeadLetterId);
        Assert.Equal(1, Assert.Single(outcome.Partitions).ParksCleared);
        Assert.Empty(runtime.Parked);
        Assert.Empty(await _host.LettersAsync("g", "poison"));
        Assert.Equal(DeadLetterStatus.Resolved, Assert.Single(await _host.LettersAsync("g", "poison", includeResolved: true)).Status);
        var again = await member.DrainAsync();
        Assert.Equal(["key-0000:0", "key-0000:1", "key-0001:0", "key-0002:0"], again.Select(d => d.Text()).Order());
        Assert.All(again, d => Assert.Equal(1, d.Attempt)); // retry counts cleared
    }

    [Fact]
    public async Task A_park_on_a_message_the_rewind_does_not_replay_is_kept()
    {
        await _host.CreateTopicAsync("keep", 1);
        await _host.CreateGroupAsync("g", topics: ["keep"]);
        await _host.PublishAsync("keep", [Message(0, 0), Message(1, 0), Message(1, 1), Message(0, 1)]);
        var member = await _host.JoinAsync("g");
        for (var round = 0; round < 20; round++)
        {
            foreach (var delivery in member.PollOk())
            {
                if (delivery.Offset == 0)
                    await member.NackAsync(delivery, TimeSpan.Zero, "bad");
                else
                    await member.AckOkAsync([delivery]);
            }
        }

        var partition = (await _host.TopicAsync("keep")).Layout.Active[0].Id;
        var outcome = await RewindAsync("g", "keep", new RewindTo.Offsets([new PartitionOffset(partition, 1)]));
        var again = await member.DrainAsync();

        Assert.Empty(outcome.Superseded);
        Assert.Single(Coordinator.Running.Single().Parked); // key 0 is still parked on offset 0's letter
        Assert.Equal(["key-0001:0", "key-0001:1"], again.Select(d => d.Text()));
        Assert.Equal(DeadLetterStatus.Open, Assert.Single(await _host.LettersAsync("g", "keep")).Status);
    }
}
