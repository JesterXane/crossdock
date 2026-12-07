using System.Buffers.Binary;
using System.Text;
using Crossdock.Messaging.Broker;
using Crossdock.Messaging.Data.Entities;
using Crossdock.Messaging.Exchanges;
using Crossdock.Messaging.Groups;
using Crossdock.Messaging.Groups.Priority;
using Crossdock.Messaging.Scheduling;
using Crossdock.Messaging.Storage;
using Crossdock.Messaging.Tests.Groups;
using Crossdock.Messaging.Topics;
using Microsoft.EntityFrameworkCore;
using Microsoft.Extensions.Time.Testing;
using static Crossdock.Messaging.Tests.Scheduling.SchedulingTestKit;

namespace Crossdock.Messaging.Tests.Scheduling;

/// <summary>
/// MSG 7 delayed and scheduled delivery, on the simulation clock (one tick is one minute): a message waits in the delay log
/// and is released to its topic, queue or exchange when it is due, once, also after a restart; a cancelled one never is.
/// </summary>
public sealed class ScheduledDeliveryTests : IAsyncLifetime
{
    private readonly FakeTimeProvider _time = new(Start);
    private readonly List<MessagingTestHost> _hosts = [];
    private MessagingTestHost _host = null!;

    public async Task InitializeAsync() => _host = await StartAsync();

    public async Task DisposeAsync()
    {
        for (var i = _hosts.Count - 1; i >= 0; i--)
            await _hosts[i].DisposeAsync(); // the first host owns the directory: disposed last
    }

    private async Task<MessagingTestHost> StartAsync(MessagingTestHost? reuse = null)
    {
        var host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { Time = _time, BackgroundServices = false, Reuse = reuse });
        _hosts.Add(host);
        return host;
    }

    /// <summary>Stops the broker and starts it again on the same files, as a restart would.</summary>
    private async Task RestartAsync()
    {
        await _host.StopAsync();
        _host = await StartAsync(_hosts[0]);
    }

    // ---- Done when ----

    [Fact]
    public async Task Done_when_a_message_scheduled_for_tick_100_is_not_delivered_at_99_and_is_delivered_at_100_once_also_after_a_restart_at_tick_50()
    {
        await _host.CreateTopicAsync("shipments", 1);
        await _host.CreateGroupAsync("dock", topics: ["shipments"]);
        var scheduled = await _host.ScheduleAsync(new ScheduleTarget.Topic("shipments"), Text("load trailer 7", "trailer-7"), new DeliveryTime.At(AtTick(100)));
        Assert.Equal(AtTick(100), scheduled.DueAt);
        Assert.Equal(7, scheduled.ScheduleId.Version);

        var member = await _host.JoinAsync("dock");
        var delivered = new List<(int Tick, GroupDelivery Delivery)>();
        while (_time.TickOf() < 50)
        {
            await _host.AdvanceTickAsync(_time);
            delivered.AddRange(member.PollOk().Select(d => (_time.TickOf(), d)));
        }

        Assert.Empty(delivered);
        Assert.Equal(1, _host.Scheduler().PendingCount);
        await RestartAsync(); // at tick 50: the index is rebuilt from the delay log
        Assert.Equal(1, _host.Scheduler().PendingCount);
        Assert.Equal(AtTick(100).ToUnixTimeMilliseconds(), _host.Scheduler().ArmedMs); // the timer is armed for the due time

        member = await _host.JoinAsync("dock");
        while (_time.TickOf() < 120)
        {
            await _host.AdvanceTickAsync(_time);
            var batch = member.PollOk();
            delivered.AddRange(batch.Select(d => (_time.TickOf(), d)));
            await member.AckOkAsync(batch);
        }

        var (tick, delivery) = Assert.Single(delivered); // once
        Assert.Equal(100, tick); // at tick 100: not at 99, not later
        Assert.Equal(("trailer-7", "load trailer 7"), (delivery.KeyText(), delivery.Text()));
        Assert.Equal(AtTick(100).ToUnixTimeMilliseconds(), delivery.Message.Timestamp); // no producer timestamp: the release time
        Assert.Single(_host.Get<MessageBroker>().TryGetOpen("shipments")!.Records()); // stored once
        var info = await _host.InspectAsync(scheduled.ScheduleId);
        Assert.Equal((ScheduleState.Released, MessageScheduler.Actor, AtTick(100)), (info.State, info.EndedBy, info.EndedAt));
    }

    [Fact]
    public async Task Done_when_a_cancelled_message_is_never_delivered_and_the_audit_shows_who_cancelled_it()
    {
        await _host.CreateTopicAsync("shipments", 1);
        await _host.CreateGroupAsync("dock", topics: ["shipments"]);
        var keep = await _host.ScheduleAsync(new ScheduleTarget.Topic("shipments"), Text("keep"), new DeliveryTime.At(AtTick(10)));
        var drop = await _host.ScheduleAsync(new ScheduleTarget.Topic("shipments"), Text("drop"), new DeliveryTime.At(AtTick(10)));
        _time.Advance(Tick * 5);

        var cancelled = await _host.CancelAsync(drop.ScheduleId, "ops:dispatcher");
        Assert.True(cancelled.IsSuccess);
        Assert.Equal((ScheduleState.Cancelled, "ops:dispatcher", AtTick(5)), (cancelled.Value.State, cancelled.Value.EndedBy, cancelled.Value.EndedAt));

        var member = await _host.JoinAsync("dock");
        var values = new List<string>();
        for (var i = 0; i < 30; i++)
        {
            await _host.AdvanceTickAsync(_time);
            var batch = member.PollOk();
            values.AddRange(batch.Select(d => d.Text()));
            await member.AckOkAsync(batch);
            if (i == 10)
                await RestartAsync(); // a restart does not bring it back
            if (i == 10)
                member = await _host.JoinAsync("dock");
        }

        Assert.Equal(["keep"], values);
        var audit = await _host.ScheduleAuditAsync();
        var dropRows = audit.Where(a => a.Action.ScheduleId == drop.ScheduleId).ToList();
        Assert.Equal(
            [(ScheduleCodes.Scheduled, Operator, AtTick(0).UtcDateTime), (ScheduleCodes.Cancelled, "ops:dispatcher", AtTick(5).UtcDateTime)],
            dropRows.Select(a => (a.Action.ActionCode, a.Action.Actor, a.Action.At)));
        Assert.Equal(
            [(ScheduleCodes.Scheduled, Operator), (ScheduleCodes.Released, MessageScheduler.Actor)],
            audit.Where(a => a.Action.ScheduleId == keep.ScheduleId).Select(a => (a.Action.ActionCode, a.Action.Actor)));
    }

    // ---- When it is due ----

    [Fact]
    public async Task A_delay_counts_from_the_broker_clock_and_an_absolute_time_is_used_as_given()
    {
        await _host.CreateTopicAsync("t", 1);
        _time.Advance(Tick * 3);
        var after = await _host.ScheduleAsync(new ScheduleTarget.Topic("t"), Text("after"), new DeliveryTime.After(TimeSpan.FromMinutes(30)));
        var at = await _host.ScheduleAsync(new ScheduleTarget.Topic("t"), Text("at"), new DeliveryTime.At(AtTick(20)));

        Assert.Equal((AtTick(33), AtTick(20)), (after.DueAt, at.DueAt));
        Assert.Equal(["at", "after"], (await _host.ListAsync()).Select(i => i.ScheduleId == at.ScheduleId ? "at" : "after")); // earliest due first

        _time.Advance(AtTick(20) - _time.GetUtcNow());
        await _host.SettleAsync();
        Assert.Equal(["at"], (await _host.TopicAsync("t")).Records().Select(r => r.Value()));
        _time.Advance(AtTick(33) - _time.GetUtcNow() - TimeSpan.FromMilliseconds(1));
        await _host.SettleAsync();
        Assert.Single((await _host.TopicAsync("t")).Records()); // one millisecond early: still waiting
        _time.Advance(TimeSpan.FromMilliseconds(1));
        await _host.SettleAsync();
        Assert.Equal(["at", "after"], (await _host.TopicAsync("t")).Records().Select(r => r.Value()));
    }

    [Fact]
    public async Task A_time_in_the_past_is_released_at_once_and_still_gets_a_schedule_id()
    {
        await _host.CreateTopicAsync("t", 1);
        _time.Advance(Tick * 10);
        var past = await _host.ScheduleAsync(new ScheduleTarget.Topic("t"), Text("late"), new DeliveryTime.At(AtTick(2)));
        var zero = await _host.ScheduleAsync(new ScheduleTarget.Topic("t"), Text("now"), new DeliveryTime.After(TimeSpan.Zero));
        await _host.SettleAsync();

        Assert.NotEqual(Guid.Empty, past.ScheduleId);
        Assert.Equal(AtTick(2), past.DueAt);
        Assert.Equal(["late", "now"], (await _host.TopicAsync("t")).Records().Select(r => r.Value()));
        Assert.Equal(ScheduleState.Released, (await _host.InspectAsync(past.ScheduleId)).State);
    }

    [Fact]
    public async Task Many_messages_due_at_the_same_tick_are_released_in_the_order_they_were_scheduled_each_once()
    {
        const int count = 2_000; // several release batches
        await _host.CreateTopicAsync("t", 1);
        for (var i = 0; i < count; i++)
            await _host.ScheduleAsync(new ScheduleTarget.Topic("t"), Text(i.ToString("D5", System.Globalization.CultureInfo.InvariantCulture)), new DeliveryTime.At(AtTick(10)));

        _time.Advance(Tick * 9);
        await _host.SettleAsync();
        Assert.Empty((await _host.TopicAsync("t")).Records());
        await _host.AdvanceTickAsync(_time);

        var values = (await _host.TopicAsync("t")).Records().Select(r => r.Value()).ToList();
        Assert.Equal(Enumerable.Range(0, count).Select(i => i.ToString("D5", System.Globalization.CultureInfo.InvariantCulture)), values);
        Assert.Equal((0, (long)count), (_host.Scheduler().PendingCount, _host.Scheduler().Released));
        Assert.All((await _host.TopicAsync("t")).Records(), r => Assert.Equal(AtTick(10).ToUnixTimeMilliseconds(), r.Timestamp));
    }

    // ---- Targets ----

    [Fact]
    public async Task A_message_for_a_queue_goes_through_the_default_exchange_and_keeps_its_lane_and_ttl()
    {
        var declared = await _host.ExchangeAsync(c => c.HandleAsync(new DeclareQueue("picks", Lanes: LaneWeights.Default, Config: TestConfigs.Small())));
        Assert.True(declared.IsSuccess);
        await _host.CreateGroupAsync("pickers", queues: ["picks"]);
        await _host.ScheduleAsync(new ScheduleTarget.Queue("picks"), Text("rush order", "o-1"), new DeliveryTime.At(AtTick(5)), TimeSpan.FromMinutes(30), PriorityLane.High);

        _time.Advance(Tick * 5);
        await _host.SettleAsync();
        var member = await _host.JoinAsync("pickers");
        var delivery = Assert.Single(member.PollOk());

        Assert.Equal(("picks", "picks", "rush order"), (delivery.Queue, delivery.RoutingKey, delivery.Text()));
        var pointer = Assert.Single((await _host.TopicAsync(ExchangeNames.QueueTopic("picks"))).Records());
        Assert.Equal(PriorityLane.High, ReservedHeaders.LaneOf(pointer.Headers));
        Assert.Equal(AtTick(35).ToUnixTimeMilliseconds(), ReservedHeaders.ExpiryOf(pointer.Headers)); // TTL from the release
        var marker = DelayFormat.ReleasedFromOf(delivery.Message.Headers);
        Assert.NotNull(marker);
        Assert.Equal(_host.Scheduler().DelayLog!.Layout.Partitions[0].Id, marker.Value.PartitionId);
    }

    [Fact]
    public async Task An_exchange_routes_a_scheduled_message_with_the_bindings_that_exist_when_it_is_due()
    {
        await _host.DeclareExchangeAsync("dispatch", ExchangeType.Direct);
        await _host.DeclareQueueAsync("early");
        await _host.DeclareQueueAsync("late");
        await _host.BindQueueAsync("dispatch", "early", ExchangeTestKit.Key("truck"));
        await _host.ScheduleAsync(new ScheduleTarget.Exchange("dispatch", "truck"), Text("route me"), new DeliveryTime.At(AtTick(10)));

        // The bindings change while it waits: "early" is unbound, "late" is bound.
        Assert.True((await _host.ExchangeAsync(c => c.HandleAsync(new Unbind("dispatch", new BindingDestination.ToQueue("early"), ExchangeTestKit.Key("truck"))))).IsSuccess);
        await _host.BindQueueAsync("dispatch", "late", ExchangeTestKit.Key("truck"));
        _time.Advance(Tick * 10);
        await _host.SettleAsync();

        Assert.Empty(await _host.ValuesAsync("early"));
        Assert.Equal(["route me"], await _host.ValuesAsync("late"));
    }

    [Fact]
    public async Task A_release_whose_target_is_gone_or_unroutable_is_recorded_as_released_with_the_reason_and_delivers_nothing()
    {
        await _host.CreateTopicAsync("gone", 1);
        await _host.DeclareExchangeAsync("nowhere", ExchangeType.Direct);
        var toGone = await _host.ScheduleAsync(new ScheduleTarget.Topic("gone"), Text("a"), new DeliveryTime.At(AtTick(5)));
        var unroutable = await _host.ScheduleAsync(new ScheduleTarget.Exchange("nowhere", "k"), Text("b"), new DeliveryTime.At(AtTick(5)));
        await using (var scope = _host.Scope(TopicTestKit.Actor))
            Assert.True((await scope.Get<TopicCommands>().HandleAsync(new DeleteTopic("gone"))).IsSuccess);

        _time.Advance(Tick * 5);
        await _host.SettleAsync();

        Assert.Equal(2, _host.Scheduler().FailedReleases);
        var gone = await _host.InspectAsync(toGone.ScheduleId);
        Assert.Equal(ScheduleState.Released, gone.State);
        Assert.Contains("no longer exists", gone.ReleaseFailure, StringComparison.Ordinal);
        Assert.Contains("Unroutable", (await _host.InspectAsync(unroutable.ScheduleId)).ReleaseFailure, StringComparison.Ordinal);
        var audit = await _host.ScheduleAuditAsync();
        Assert.Equal(2, audit.Count(a => a.Failure is not null));
        Assert.Equal(ScheduleState.Released, (await _host.InspectAsync(toGone.ScheduleId)).State); // from the database now
    }

    // ---- Cancel, list and inspect ----

    [Fact]
    public async Task Cancel_returns_a_typed_error_when_already_released_already_cancelled_or_unknown_also_after_a_restart()
    {
        await _host.CreateTopicAsync("t", 1);
        var released = await _host.ScheduleAsync(new ScheduleTarget.Topic("t"), Text("r"), new DeliveryTime.At(AtTick(1)));
        var cancelled = await _host.ScheduleAsync(new ScheduleTarget.Topic("t"), Text("c"), new DeliveryTime.At(AtTick(50)));
        await _host.AdvanceTickAsync(_time);
        Assert.True((await _host.CancelAsync(cancelled.ScheduleId)).IsSuccess);

        for (var restart = 0; restart < 2; restart++)
        {
            Assert.Equal(SchedulingErrorCode.AlreadyReleased, (await _host.CancelAsync(released.ScheduleId)).Error.Code);
            Assert.Equal(SchedulingErrorCode.AlreadyCancelled, (await _host.CancelAsync(cancelled.ScheduleId)).Error.Code);
            Assert.Equal(SchedulingErrorCode.Unknown, (await _host.CancelAsync(BrokerIds.New(_time))).Error.Code);
            await RestartAsync();
        }

        var unknown = await _host.ScheduleCommandAsync(c => c.HandleAsync(new InspectScheduled(Guid.Empty)));
        Assert.Equal(SchedulingErrorCode.Unknown, unknown.Error.Code);
        Assert.Single(await _host.ScheduleAuditAsync(), a => a.Action.ActionCode == ScheduleCodes.Cancelled); // a refused cancel writes nothing
    }

    [Fact]
    public async Task List_shows_the_waiting_messages_earliest_first_and_inspect_shows_target_due_time_actor_key_ttl_and_lane()
    {
        await _host.CreateTopicAsync("t", 1);
        await _host.ExchangeAsync(c => c.HandleAsync(new DeclareQueue("q", Lanes: LaneWeights.Default, Config: TestConfigs.Small())));
        var topic = await _host.TopicAsync("t");
        var queue = _host.Get<ExchangeBroker>().FindQueue("q")!;
        var later = await _host.ScheduleAsync(new ScheduleTarget.Topic("t"), Text("later", "k1"), new DeliveryTime.At(AtTick(30)), TimeSpan.FromMinutes(5));
        var sooner = await _host.ScheduleAsync(new ScheduleTarget.Queue("q"), Text("sooner", "k2"), new DeliveryTime.At(AtTick(10)), lane: PriorityLane.Low, actor: "ops:other");

        var list = await _host.ListAsync();
        Assert.Equal([sooner.ScheduleId, later.ScheduleId], list.Select(i => i.ScheduleId));
        Assert.Equal([later.ScheduleId], (await _host.ListAsync(limit: 2)).Skip(1).Select(i => i.ScheduleId));
        Assert.Equal(SchedulingErrorCode.InvalidLimit, (await _host.ScheduleCommandAsync(c => c.HandleAsync(new ListScheduled(0)))).Error.Code);

        var info = await _host.InspectAsync(later.ScheduleId);
        Assert.Equal(
            (ScheduleState.Pending, TargetKind.Topic, topic.Id, AtTick(30), AtTick(0), Operator, "k1", TimeSpan.FromMinutes(5), (PriorityLane?)null),
            (info.State, info.TargetKind, info.TargetId, info.DueAt, info.ScheduledAt, info.ScheduledBy, Encoding.UTF8.GetString(info.Key!), info.Ttl, info.Lane));
        var other = await _host.InspectAsync(sooner.ScheduleId);
        Assert.Equal((TargetKind.Queue, queue.Definition.Id, "ops:other", PriorityLane.Low), (other.TargetKind, other.TargetId, other.ScheduledBy, other.Lane));

        await RestartAsync(); // the same, rebuilt from the delay log
        Assert.Equal(list, (await _host.ListAsync()).Select(i => i with { Key = list.Single(l => l.ScheduleId == i.ScheduleId).Key }));
    }

    // ---- Validation ----

    [Fact]
    public async Task A_schedule_is_refused_with_a_typed_error_for_a_missing_target_a_lane_on_a_topic_a_bad_ttl_or_a_reserved_header()
    {
        await _host.CreateTopicAsync("t", 1);
        await _host.DeclareQueueAsync("q");

        async Task<SchedulingErrorCode> Refused(ScheduleMessage command) =>
            (await _host.ScheduleCommandAsync(c => c.HandleAsync(command))).Error.Code;

        var when = new DeliveryTime.At(AtTick(5));
        Assert.Equal(SchedulingErrorCode.TargetNotFound, await Refused(new ScheduleMessage(new ScheduleTarget.Topic("missing"), Text("x"), when)));
        Assert.Equal(SchedulingErrorCode.TargetNotFound, await Refused(new ScheduleMessage(new ScheduleTarget.Topic(MessageScheduler.TopicName), Text("x"), when)));
        Assert.Equal(SchedulingErrorCode.TargetNotFound, await Refused(new ScheduleMessage(new ScheduleTarget.Queue("missing"), Text("x"), when)));
        Assert.Equal(SchedulingErrorCode.TargetNotFound, await Refused(new ScheduleMessage(new ScheduleTarget.Exchange("missing", "k"), Text("x"), when)));
        Assert.Equal(SchedulingErrorCode.LaneNotAllowed, await Refused(new ScheduleMessage(new ScheduleTarget.Topic("t"), Text("x"), when, Lane: PriorityLane.High)));
        Assert.Equal(SchedulingErrorCode.InvalidTtl, await Refused(new ScheduleMessage(new ScheduleTarget.Topic("t"), Text("x"), when, TimeSpan.Zero)));
        Assert.Equal(SchedulingErrorCode.InvalidTtl, await Refused(new ScheduleMessage(new ScheduleTarget.Topic("t"), Text("x"), when, TimeSpan.FromTicks(1))));
        Assert.Equal(SchedulingErrorCode.InvalidMessage, await Refused(new ScheduleMessage(new ScheduleTarget.Queue("q"), new AppendRecord(null, null), when)));
        foreach (var name in new[] { "__ttl.expires-at", "__lane", "__delay.released-from" })
        {
            var forged = Text("x") with { Headers = [new RecordHeader(name, new byte[24])] };
            Assert.Equal(SchedulingErrorCode.ReservedHeader, await Refused(new ScheduleMessage(new ScheduleTarget.Topic("t"), forged, when)));
        }

        Assert.Equal(0, _host.Scheduler().PendingCount);
        Assert.Null(_host.Scheduler().DelayLog); // nothing was written: the delay log is created with the first message
    }

    [Fact]
    public async Task A_lane_on_a_queue_without_lanes_is_ignored()
    {
        await _host.DeclareQueueAsync("plain");
        await _host.ScheduleAsync(new ScheduleTarget.Queue("plain"), Text("x"), new DeliveryTime.At(AtTick(1)), lane: PriorityLane.High);
        await _host.AdvanceTickAsync(_time);

        var pointer = Assert.Single((await _host.TopicAsync(ExchangeNames.QueueTopic("plain"))).Records());
        Assert.DoesNotContain(pointer.Headers, h => h.Key == ReservedHeaders.Lane);
    }

    // ---- The delay log ----

    [Fact]
    public async Task The_delay_log_is_a_hidden_compacted_topic_and_a_waiting_message_keeps_its_value_headers_and_reserved_block()
    {
        await _host.CreateTopicAsync("t", 1);
        var message = new AppendRecord("k"u8.ToArray(), "v"u8.ToArray(), 1234, [new RecordHeader("trace", "abc"u8.ToArray())]);
        var scheduled = await _host.ScheduleAsync(new ScheduleTarget.Topic("t"), message, new DeliveryTime.At(AtTick(10)), TimeSpan.FromMinutes(2));

        var log = _host.Scheduler().DelayLog!;
        Assert.Equal(MessageScheduler.TopicName, log.Name);
        var config = log.Definition.Config;
        Assert.Equal((CleanupPolicy.Compact, FsyncPolicy.BeforeAcknowledgement, long.MaxValue, (long?)null), (config.CleanupPolicy, config.FsyncPolicy, config.RetentionMs, config.RetentionBytes));
        Assert.Equal((new PartitionBounds(1, 1), (AutoscaleSettings?)null), (log.Definition.Bounds, log.Definition.Autoscale));

        var record = Assert.Single(log.Records());
        Assert.Equal(scheduled.ScheduleId, new Guid(record.Key, bigEndian: true));
        Assert.Equal("v", record.Value());
        Assert.Equal(AtTick(0).ToUnixTimeMilliseconds(), record.Timestamp); // when it was scheduled
        Assert.Equal(
            ["trace", "__delay.version", "__delay.record", "__delay.target.kind", "__delay.target", "__delay.due", "__delay.key", "__delay.timestamp", "__delay.ttl", "__delay.actor"],
            record.Headers.Select(h => h.Key));
        Assert.Equal(AtTick(10).ToUnixTimeMilliseconds(), BinaryPrimitives.ReadInt64BigEndian(record.Headers.Single(h => h.Key == DelayFormat.Due).Value));

        await _host.AdvanceTickAsync(_time);
        _time.Advance(Tick * 9);
        await _host.SettleAsync();
        var released = Assert.Single((await _host.TopicAsync("t")).Records());
        Assert.Equal(1234, released.Timestamp); // the producer's timestamp is kept
        Assert.Equal(["trace", "__delay.released-from", ReservedHeaders.ExpiresAt], released.Headers.Select(h => h.Key));
        Assert.Equal(AtTick(12).ToUnixTimeMilliseconds(), ReservedHeaders.ExpiryOf(released.Headers)); // TTL from the release, not the producer timestamp

        // The release wrote an intent, the message, then tombstones of the schedule id and the intent.
        var types = log.Records().Select(r => (DelayFormat.Classify(r).Type, r.IsTombstone)).ToList();
        Assert.Equal([(DelayRecordType.Schedule, false), (DelayRecordType.Intent, false), (DelayRecordType.Released, true), (DelayRecordType.Intent, true)], types);
    }

    [Fact]
    public async Task A_release_found_in_its_target_after_a_crash_is_settled_with_only_its_tombstone_and_the_audit_is_reconciled()
    {
        await _host.CreateTopicAsync("t", 1);
        var scheduled = await _host.ScheduleAsync(new ScheduleTarget.Topic("t"), Text("once"), new DeliveryTime.At(AtTick(10)));
        var log = _host.Scheduler().DelayLog!;
        var target = await _host.TopicAsync("t");
        var position = log.Records().Single();

        // A crash after step 2: the intent and the published message (with its marker) are on disk; the tombstone is not.
        var ends = target.Handles.Select(h => new PartitionEnd(h.Id, h.Log!.LogEndOffset)).ToList();
        Assert.True((await log.PublishAsync([DelayFormat.Intent(new ReleaseIntent(scheduled.ScheduleId, target.Id, ends))])).IsSuccess);
        var marker = new RecordHeader(DelayFormat.ReleasedFrom, DelayFormat.Marker(log.Layout.Partitions[0].Id, position.Offset));
        Assert.True((await target.PublishAsync([Text("once") with { Headers = [marker] }])).IsSuccess);
        await RestartAsync();

        Assert.Equal((0, 1L), (_host.Scheduler().PendingCount, _host.Scheduler().RecoveredFromMarker));
        _time.Advance(Tick * 20);
        await _host.SettleAsync();
        Assert.Single((await _host.TopicAsync("t")).Records()); // not published again
        Assert.Equal(ScheduleState.Released, (await _host.InspectAsync(scheduled.ScheduleId)).State);
        Assert.Equal([ScheduleCodes.Scheduled, ScheduleCodes.Released], (await _host.ScheduleAuditAsync()).Select(a => a.Action.ActionCode));
    }

    [Fact]
    public async Task An_audit_row_lost_in_a_crash_is_written_from_the_delay_log_at_startup()
    {
        await _host.CreateTopicAsync("t", 1);
        var waiting = await _host.ScheduleAsync(new ScheduleTarget.Topic("t"), Text("w"), new DeliveryTime.At(AtTick(50)));
        var done = await _host.ScheduleAsync(new ScheduleTarget.Topic("t"), Text("d"), new DeliveryTime.At(AtTick(1)));
        await _host.AdvanceTickAsync(_time);
        Assert.Equal(3, (await _host.ScheduleAuditAsync()).Count);

        await using (var scope = _host.Scope("test:crash"))
        {
            var db = scope.Db();
            db.ScheduledMessages.RemoveRange(db.ScheduledMessages);
            db.ScheduleActions.RemoveRange(db.ScheduleActions);
            await db.SaveChangesAsync();
        }

        await RestartAsync();
        var audit = await _host.ScheduleAuditAsync();
        Assert.Equal(
            [(waiting.ScheduleId, ScheduleCodes.Scheduled), (done.ScheduleId, ScheduleCodes.Released), (done.ScheduleId, ScheduleCodes.Scheduled)],
            audit.Select(a => (a.Action.ScheduleId, a.Action.ActionCode)).OrderBy(a => a.ScheduleId).ThenBy(a => a.ActionCode, StringComparer.Ordinal));
        var scheduledRow = audit.Single(a => a.Action.ScheduleId == done.ScheduleId && a.Action.ActionCode == ScheduleCodes.Scheduled);
        Assert.Equal((Operator, AtTick(0).UtcDateTime, AtTick(1).UtcDateTime), (scheduledRow.Action.Actor, scheduledRow.Action.At, scheduledRow.Detail!.DueAt));
    }

    [Fact]
    public async Task Schedule_and_release_are_change_logged_with_their_actors()
    {
        await _host.CreateTopicAsync("t", 1);
        await _host.ScheduleAsync(new ScheduleTarget.Topic("t"), Text("x"), new DeliveryTime.At(AtTick(1)), actor: "ops:planner");
        await _host.AdvanceTickAsync(_time);
        await _host.ScheduleAuditAsync();

        await using var scope = _host.Scope();
        var db = scope.Db();
        var tables = await (from c in db.Set<Crossdock.Infrastructure.ChangeLog.Change>()
                            join s in db.Set<Crossdock.Infrastructure.ChangeLog.ChangeSet>() on c.ChangeSetId equals s.Id
                            where c.TableName == "messaging_schedule_actions" || c.TableName == "messaging_scheduled_messages"
                            select new { c.TableName, s.Actor }).ToListAsync();
        Assert.Contains(tables, t => t.TableName == "messaging_schedule_actions" && t.Actor == "ops:planner");
        Assert.Contains(tables, t => t.TableName == "messaging_scheduled_messages" && t.Actor == "ops:planner");
        Assert.Contains(tables, t => t.TableName == "messaging_schedule_actions" && t.Actor == MessageScheduler.Actor);
    }
}
