using Crossdock.Messaging.Data.Entities;
using Crossdock.Messaging.Groups;
using Crossdock.Messaging.Groups.DeadLetters;
using Crossdock.Messaging.Groups.Offsets;
using Crossdock.Messaging.Groups.Replay;
using Microsoft.EntityFrameworkCore;
using Microsoft.Extensions.Time.Testing;
using static Crossdock.Messaging.Tests.Groups.ReplayTestKit;
using static Crossdock.Messaging.Tests.TopicTestKit;

namespace Crossdock.Messaging.Tests.Groups;

/// <summary>
/// MSG 6 replay commands: the RewindGroup command's typed errors, the audit of every rewind (who, when, from where to where,
/// per partition) and of the dead letters it supersedes, Subscribe's audited start position, the marker records of
/// <c>__consumer_offsets</c>, and the startup reconciliation that writes a rewind's audit after a crash.
/// </summary>
public sealed class ReplayAuditTests : IAsyncLifetime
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

    [Fact]
    public async Task A_rewind_to_a_time_is_audited_with_its_actor_its_time_and_each_partition_from_and_to()
    {
        await _host.CreateTopicAsync("orders", 2);
        await _host.CreateGroupAsync("pickers", topics: ["orders"]);
        for (var seq = 0; seq < 10; seq++)
        {
            await _host.PublishAsync("orders", [.. Enumerable.Range(0, 4).Select(k => Message(k, seq))]);
            _time.Advance(TimeSpan.FromSeconds(1));
        }

        await (await _host.JoinAsync("pickers")).DrainAsync();
        var at = GroupTestKit.Start.AddSeconds(6);

        var rewound = await _host.RewindOkAsync("pickers", "orders", new RewindTo.Time(at), actor: "ops:alice");

        var action = Assert.Single(await _host.GroupActionsAsync());
        Assert.Equal((rewound.ActionId, rewound.GroupId, ReplayCodes.Rewound, "ops:alice"), (action.Id, action.GroupId, action.ActionCode, action.Actor));
        Assert.Equal(_time.GetUtcNow().UtcDateTime, action.At);
        var rewind = await _host.DbAsync(db => db.Rewinds.SingleAsync(r => r.ActionId == action.Id));
        Assert.Equal((rewound.TopicId, ReplayCodes.Time), (rewind.TopicId, rewind.TargetCode));
        Assert.Equal(at.UtcDateTime, (await _host.DbAsync(db => db.RewindTimes.SingleAsync(r => r.ActionId == action.Id))).AtUtc);
        var partitions = await _host.DbAsync(db => db.RewindPartitions.Where(p => p.ActionId == action.Id).ToListAsync());
        Assert.Equal(2, partitions.Count);
        Assert.Equal(40, partitions.Sum(p => p.FromCommitted)); // every message was acked before the rewind
        Assert.Equal(rewound.Outcome.Partitions.Select(p => (p.PartitionId, p.ToOffset)).Order(), partitions.Select(p => (p.PartitionId, p.ToOffset)).Order());
        Assert.Empty(_host.Get<GroupCoordinator>().Offsets.Markers(OffsetRecord.RewindPendingType)); // tombstoned once audited
    }

    [Fact]
    public async Task A_rewind_to_earliest_latest_or_offsets_records_its_target_and_no_time()
    {
        await _host.CreateTopicAsync("t", 1);
        await _host.CreateGroupAsync("g", topics: ["t"]);
        await _host.PublishAsync("t", [.. Enumerable.Range(0, 10).Select(k => Message(k, 0))]);
        await (await _host.JoinAsync("g")).DrainAsync();
        var partition = (await _host.TopicAsync("t")).Layout.Active[0].Id;

        await _host.RewindOkAsync("g", "t", new RewindTo.Earliest());
        await _host.RewindOkAsync("g", "t", new RewindTo.Latest());
        await _host.RewindOkAsync("g", "t", new RewindTo.Offsets([new PartitionOffset(partition, 4)]));

        var rewinds = await _host.DbAsync(db => db.Rewinds.ToListAsync());
        Assert.Equal([ReplayCodes.Earliest, ReplayCodes.Latest, ReplayCodes.Offsets], rewinds.OrderBy(r => r.ActionId).Select(r => r.TargetCode));
        Assert.Empty(await _host.DbAsync(db => db.RewindTimes.ToListAsync()));
        var last = (await _host.DbAsync(db => db.RewindPartitions.ToListAsync())).OrderBy(p => p.ActionId).Last();
        Assert.Equal((10L, 4L), (last.FromCommitted, last.ToOffset));
    }

    [Fact]
    public async Task The_rewind_command_returns_a_typed_error_and_changes_nothing_for_a_bad_target()
    {
        await _host.CreateTopicAsync("t", 2);
        await _host.CreateTopicAsync("other", 1);
        await _host.CreateGroupAsync("g", topics: ["t"]);
        await _host.PublishAsync("t", [.. Enumerable.Range(0, 10).Select(k => Message(k, 0))]);
        var topic = await _host.TopicAsync("t");
        var p0 = topic.Layout.Active[0].Id;
        var foreign = (await _host.TopicAsync("other")).Layout.Active[0].Id;

        async Task<ReplayErrorCode> ErrorOf(RewindGroup command)
        {
            var result = await _host.RewindAsync(command);
            Assert.True(result.IsFailure);
            return result.Error.Code;
        }

        var t = new SubscriptionTarget.Topic("t");
        Assert.Equal(ReplayErrorCode.GroupNotFound, await ErrorOf(new RewindGroup("nobody", t, new RewindTo.Earliest())));
        Assert.Equal(ReplayErrorCode.TopicNotFound, await ErrorOf(new RewindGroup("g", new SubscriptionTarget.Topic("missing"), new RewindTo.Earliest())));
        Assert.Equal(ReplayErrorCode.QueueNotFound, await ErrorOf(new RewindGroup("g", new SubscriptionTarget.Queue("missing"), new RewindTo.Earliest())));
        Assert.Equal(ReplayErrorCode.NotSubscribed, await ErrorOf(new RewindGroup("g", new SubscriptionTarget.Topic("other"), new RewindTo.Earliest())));
        Assert.Equal(ReplayErrorCode.NoPartitions, await ErrorOf(new RewindGroup("g", t, new RewindTo.Offsets([]))));
        Assert.Equal(ReplayErrorCode.DuplicatePartition, await ErrorOf(new RewindGroup("g", t, new RewindTo.Offsets([new(p0, 0), new(p0, 1)]))));
        Assert.Equal(ReplayErrorCode.PartitionNotFound, await ErrorOf(new RewindGroup("g", t, new RewindTo.Offsets([new(foreign, 0)]))));
        Assert.Equal(ReplayErrorCode.OffsetOutOfRange, await ErrorOf(new RewindGroup("g", t, new RewindTo.Offsets([new(p0, 1_000)]))));
        Assert.Equal(ReplayErrorCode.OffsetOutOfRange, await ErrorOf(new RewindGroup("g", t, new RewindTo.Offsets([new(p0, -1)]))));

        Assert.Empty(await _host.GroupActionsAsync());
    }

    [Fact]
    public async Task A_superseded_dead_letter_is_audited_as_SUPERSEDED_and_linked_to_its_rewind()
    {
        await _host.CreateTopicAsync("poison", 1);
        await _host.CreateGroupAsync("g", topics: ["poison"]);
        await _host.PublishAsync("poison", [Message(0, 0), Message(1, 0)]);
        var member = await _host.JoinAsync("g");
        for (var round = 0; round < 10; round++)
        {
            foreach (var delivery in member.PollOk())
            {
                if (delivery.KeyText() == Key(0))
                    await member.NackAsync(delivery, TimeSpan.Zero, "bad");
                else
                    await member.AckOkAsync([delivery]);
            }
        }

        var letter = Assert.Single(await _host.LettersAsync("g", "poison"));
        var rewound = await _host.RewindOkAsync("g", "poison", new RewindTo.Earliest());

        var supersede = Assert.Single(await _host.DbAsync(db => db.DeadLetterSupersedes.ToListAsync()));
        Assert.Equal(rewound.ActionId, supersede.RewindActionId);
        var letterAction = await _host.DbAsync(db => db.DeadLetterRecords.Where(r => r.DeadLetterId == letter.Id).Select(r => r.ActionId).SingleAsync());
        Assert.Equal(letterAction, supersede.DeadLetterActionId);
        var action = await _host.DbAsync(db => db.DeadLetterActions.SingleAsync(a => a.Id == supersede.ActionId));
        Assert.Equal((DeadLetterCodes.Superseded, Operator, rewound.GroupId), (action.ActionCode, action.Actor, action.GroupId));

        // Deleting the group removes the supersede with the rest of its audit.
        member.Leave();
        var deleted = await _host.GroupAsync(c => c.HandleAsync(new DeleteGroup("g")));
        Assert.True(deleted.IsSuccess, deleted.IsFailure ? deleted.Error.Message : null);
        Assert.Empty(await _host.DbAsync(db => db.DeadLetterSupersedes.ToListAsync()));
        Assert.Empty(await _host.GroupActionsAsync());
    }

    [Fact]
    public async Task A_start_position_is_audited_with_its_position_time_and_partition_offsets()
    {
        await _host.CreateTopicAsync("t", 2);
        for (var seq = 0; seq < 5; seq++)
        {
            await _host.PublishAsync("t", [.. Enumerable.Range(0, 4).Select(k => Message(k, seq))]);
            _time.Advance(TimeSpan.FromSeconds(1));
        }

        await _host.CreateGroupAsync("g");
        var at = GroupTestKit.Start.AddSeconds(3);
        var subscribed = await _host.GroupAsync(c => c.HandleAsync(new Subscribe("g", new SubscriptionTarget.Topic("t"), new RewindTo.Time(at))));
        Assert.True(subscribed.IsSuccess);

        var action = Assert.Single(await _host.GroupActionsAsync());
        Assert.Equal((ReplayCodes.StartPosition, ExchangeTestKit.Actor), (action.ActionCode, action.Actor));
        var start = await _host.DbAsync(db => db.StartPositions.SingleAsync());
        Assert.Equal((subscribed.Value.TopicId, ReplayCodes.Time), (start.TopicId, start.PositionCode));
        Assert.Equal(at.UtcDateTime, (await _host.DbAsync(db => db.StartPositionTimes.SingleAsync())).AtUtc);
        var offsets = await _host.DbAsync(db => db.StartPositionPartitions.ToListAsync());
        Assert.Equal(2, offsets.Count);
        Assert.Equal(8, (await (await _host.JoinAsync("g")).DrainAsync()).Count); // the sequences stamped at 3 s and 4 s, 4 keys each
    }

    [Fact]
    public async Task Subscribe_without_a_start_keeps_saved_progress_and_with_one_replaces_it()
    {
        await _host.CreateTopicAsync("t", 1);
        await _host.PublishAsync("t", [.. Enumerable.Range(0, 10).Select(k => Message(k, 0))]);
        await _host.CreateGroupAsync("g", topics: ["t"]);
        var member = await _host.JoinAsync("g");
        Assert.Equal(10, (await member.DrainAsync()).Count);
        var t = new SubscriptionTarget.Topic("t");

        Assert.True((await _host.GroupAsync(c => c.HandleAsync(new Unsubscribe("g", t)))).IsSuccess);
        Assert.True((await _host.GroupAsync(c => c.HandleAsync(new Subscribe("g", t)))).IsSuccess);
        Assert.Empty(await member.DrainAsync()); // progress kept

        Assert.True((await _host.GroupAsync(c => c.HandleAsync(new Unsubscribe("g", t)))).IsSuccess);
        Assert.True((await _host.GroupAsync(c => c.HandleAsync(new Subscribe("g", t, new RewindTo.Earliest())))).IsSuccess);
        Assert.Equal(10, (await member.DrainAsync()).Count); // replaced by the start

        var refused = await _host.GroupAsync(c => c.HandleAsync(new Subscribe("g", new SubscriptionTarget.Topic("t"), new RewindTo.Offsets([]))));
        Assert.Equal(GroupErrorCode.InvalidStart, refused.Error.Code);
    }

    [Fact]
    public async Task A_rewind_marker_left_by_a_crash_is_audited_at_startup_and_then_tombstoned()
    {
        await _host.CreateTopicAsync("t", 1);
        var group = await _host.CreateGroupAsync("g", topics: ["t"]);
        var topic = await _host.TopicAsync("t");
        var partition = topic.Layout.Active[0].Id;
        var offsets = _host.Get<GroupCoordinator>().Offsets;
        var marker = new RewindMarker(
            Guid.CreateVersion7(), "ops:bob", GroupTestKit.Start.ToUnixTimeMilliseconds(), group.Id, topic.Id, ReplayCodes.Offsets, null,
            [new PartitionRewound(partition, 7, 3, null, 0, 1, 0)], [], []);
        await offsets.WriteAtomicallyAsync([OffsetWrite.ForMarker(marker.Key, ReplayMarkers.Encode(marker), 1)]);
        await _host.StopAsync();

        _host = await StartAsync(_hosts[0]);
        await _host.Get<GroupCoordinator>().StartPendingAsync();

        var action = Assert.Single(await _host.GroupActionsAsync());
        Assert.Equal((marker.ActionId, "ops:bob", ReplayCodes.Rewound), (action.Id, action.Actor, action.ActionCode));
        var row = await _host.DbAsync(db => db.RewindPartitions.SingleAsync());
        Assert.Equal((7L, 3L, 1), (row.FromCommitted, row.ToOffset, row.RetriesCleared));
        Assert.Empty(_host.Get<GroupCoordinator>().Offsets.Markers(OffsetRecord.RewindPendingType));

        // Written once: another restart finds no marker and adds nothing.
        await _host.StopAsync();
        _host = await StartAsync(_hosts[0]);
        await _host.Get<GroupCoordinator>().StartPendingAsync();
        Assert.Single(await _host.GroupActionsAsync());
    }

    [Fact]
    public void Markers_round_trip_through_their_encoding_and_the_offsets_key_accepts_types_3_and_4()
    {
        var rewind = new RewindMarker(
            Guid.CreateVersion7(), "ops:é", 1_700_000_000_123, Guid.CreateVersion7(), Guid.CreateVersion7(), ReplayCodes.Time, 1_700_000_000_000,
            [new PartitionRewound(Guid.CreateVersion7(), 10, 2, 1_700_000_000_000, 3, 4, 5)], [Guid.CreateVersion7()], [new SupersededId(Guid.CreateVersion7(), Guid.CreateVersion7())]);
        var decoded = ReplayMarkers.DecodeRewind(OffsetRecord.DecodeKey(OffsetRecord.EncodeKey(rewind.Key)), ReplayMarkers.Encode(rewind));
        Assert.Equal(rewind with { Partitions = [], Waiting = [], Superseded = [] }, decoded with { Partitions = [], Waiting = [], Superseded = [] });
        Assert.Equal(rewind.Partitions, decoded.Partitions);
        Assert.Equal(rewind.Waiting, decoded.Waiting);
        Assert.Equal(rewind.Superseded, decoded.Superseded);

        var promotion = new PromotionMarker(Guid.CreateVersion7(), "system", 42, Guid.CreateVersion7(), Guid.CreateVersion7(), 30_000, 2);
        var key = OffsetRecord.DecodeKey(OffsetRecord.EncodeKey(promotion.Key));
        Assert.Equal(OffsetRecord.PromotionType, key.Type);
        Assert.Equal(promotion, ReplayMarkers.DecodePromotion(key, ReplayMarkers.Encode(promotion)));

        Assert.Throws<Storage.LogCorruptionException>(() => ReplayMarkers.DecodeRewind(rewind.Key, ReplayMarkers.Encode(rewind)[..^1]));
        var badType = OffsetRecord.EncodeKey(rewind.Key);
        badType[1] = 6; // types 1 to 5 exist (5: an inbox read position, MSG 8)
        Assert.Throws<Storage.LogCorruptionException>(() => OffsetRecord.DecodeKey(badType));
    }
}
