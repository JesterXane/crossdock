using System.Text;
using Crossdock.Messaging.Broker;
using Crossdock.Messaging.Data.Entities;
using Crossdock.Messaging.Exchanges;
using Crossdock.Messaging.Groups;
using Crossdock.Messaging.Groups.DeadLetters;
using Crossdock.Messaging.Groups.Offsets;
using Crossdock.Messaging.Scheduling;
using Crossdock.Messaging.Storage;
using Crossdock.Messaging.Tests.Groups;
using Crossdock.Messaging.Topics;
using Microsoft.EntityFrameworkCore;
using Microsoft.Extensions.Time.Testing;
using static Crossdock.Messaging.Tests.Groups.DeadLetterTestKit;
using static Crossdock.Messaging.Tests.Scheduling.SchedulingTestKit;

namespace Crossdock.Messaging.Tests.Scheduling;

/// <summary>
/// MSG 7 time to live: per message and as a topic or queue setting (the shorter wins), stamped as an absolute expiry from
/// the broker's append time, checked every time a group would deliver the message; an expired message goes to the group's
/// dead-letter queue with reason EXPIRED and does not park its key; an operator's redrive ignores TTL.
/// </summary>
public sealed class TtlTests : IAsyncLifetime
{
    private readonly FakeTimeProvider _time = new(Start);
    private MessagingTestHost _host = null!;

    public async Task InitializeAsync() =>
        _host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { Time = _time, Jitter = FixedJitter.Full, BackgroundServices = false });

    public async Task DisposeAsync() => await _host.DisposeAsync();

    private GroupRuntime Runtime => _host.Get<GroupCoordinator>().Running.Single();

    private async Task PublishAsync(string topic, AppendRecord record, TimeSpan? ttl = null)
    {
        var result = await _host.Get<MessageBroker>().PublishAsync(topic, [record], options: new PublishOptions(ttl));
        Assert.True(result.IsSuccess, result.IsFailure ? result.Error.Message : null);
    }

    private async Task<long?> PublishedExpiryAsync(string topic) =>
        ReservedHeaders.ExpiryOf((await _host.TopicAsync(topic)).Records()[^1].Headers);

    private async Task<long?> PointerExpiryAsync(string queue) =>
        ReservedHeaders.ExpiryOf((await _host.TopicAsync(ExchangeNames.QueueTopic(queue))).Records()[^1].Headers);

    private static long Ms(DateTimeOffset at) => at.ToUnixTimeMilliseconds();

    // ---- Done when ----

    [Fact]
    public async Task Done_when_an_expired_message_is_dead_lettered_with_reason_EXPIRED_and_audited()
    {
        await _host.CreateTopicAsync("quotes", 1);
        await _host.CreateGroupAsync("pricing", topics: ["quotes"]);
        await PublishAsync("quotes", Text("price quote 42: 19.99", "quote-42"), TimeSpan.FromMinutes(5));
        var member = await _host.JoinAsync("pricing");

        _time.Advance(Tick * 6);
        Assert.Empty(member.PollOk()); // expired: not delivered
        await Runtime.PumpDeadLettersAsync();

        var letter = Assert.Single(await _host.LettersAsync("pricing", "quotes"));
        Assert.Equal(
            ("quote-42", "price quote 42: 19.99", FailureKind.Expired, (string?)null, 1, AtTick(6)),
            (Encoding.UTF8.GetString(letter.Original.Key!), Encoding.UTF8.GetString(letter.Original.Value!), letter.Reason, letter.Detail, letter.Attempts, letter.DeadLetteredAt));
        Assert.Equal(1, Runtime.Expired);
        Assert.Empty(Runtime.Parked); // an expired message parks nothing
        var dlq = await _host.TopicAsync("__dlq.pricing.quotes");
        Assert.Equal("EXPIRED", Encoding.UTF8.GetString(dlq.Records().Single().Headers.Single(h => h.Key == "__dlq.reason").Value!));

        await using var scope = _host.Scope();
        var record = await scope.Db().DeadLetterRecords.AsNoTracking().SingleAsync();
        Assert.Equal((DeadLetterCodes.Expired, 1), (record.ReasonCode, record.Attempts));
        var action = await scope.Db().DeadLetterActions.AsNoTracking().SingleAsync(a => a.Id == record.ActionId);
        Assert.Equal((DeadLetterCodes.DeadLettered, DeadLetterQueues.Actor), (action.ActionCode, action.Actor));
        Assert.Empty(member.PollOk()); // and never delivered later
    }

    // ---- Where the TTL comes from ----

    [Fact]
    public async Task On_a_topic_the_shorter_of_the_message_ttl_and_the_topic_ttl_wins()
    {
        await using (var scope = _host.Scope(TopicTestKit.Actor))
            Assert.True((await scope.Get<TopicCommands>().HandleAsync(new CreateTopic("t", TopicTestKit.SmallSegments(), Ttl: TimeSpan.FromMinutes(10)))).IsSuccess);
        await PublishAsync("t", Text("none"));
        Assert.Equal(Ms(AtTick(10)), await PublishedExpiryAsync("t"));
        await PublishAsync("t", Text("shorter"), TimeSpan.FromMinutes(3));
        Assert.Equal(Ms(AtTick(3)), await PublishedExpiryAsync("t"));
        await PublishAsync("t", Text("longer"), TimeSpan.FromMinutes(20));
        Assert.Equal(Ms(AtTick(10)), await PublishedExpiryAsync("t"));

        await _host.CreateTopicAsync("plain", 1);
        await PublishAsync("plain", Text("no ttl"));
        Assert.Null(await PublishedExpiryAsync("plain"));
    }

    [Fact]
    public async Task On_a_queue_the_pointer_expires_at_the_shorter_of_the_message_ttl_and_the_queue_ttl()
    {
        Assert.True((await _host.ExchangeAsync(c => c.HandleAsync(new DeclareQueue("q", Config: TestConfigs.Small(), Ttl: TimeSpan.FromMinutes(10))))).IsSuccess);

        async Task<(long? Message, long? Pointer)> Publish(TimeSpan? ttl)
        {
            var routed = await _host.ExchangeAsync(c => c.HandleAsync(new PublishToExchange("", "q", Text("x"), ttl)));
            Assert.True(routed.IsSuccess);
            var (message, _) = _host.Get<ExchangeBroker>().Resolve(new Crossdock.Messaging.Exchanges.StoreOnce.ExchangePosition(routed.Value.ExchangePartitionId, routed.Value.ExchangeOffset));
            return (ReservedHeaders.ExpiryOf(message.Headers), await PointerExpiryAsync("q"));
        }

        Assert.Equal(((long?)null, (long?)Ms(AtTick(10))), await Publish(null));
        Assert.Equal(((long?)Ms(AtTick(3)), (long?)Ms(AtTick(3))), await Publish(TimeSpan.FromMinutes(3)));
        Assert.Equal(((long?)Ms(AtTick(20)), (long?)Ms(AtTick(10))), await Publish(TimeSpan.FromMinutes(20)));
    }

    [Fact]
    public async Task The_expiry_counts_from_the_broker_append_time_not_the_producer_timestamp_and_now_at_the_expiry_is_expired()
    {
        await _host.CreateTopicAsync("t", 1);
        await _host.CreateGroupAsync("g", topics: ["t"]);
        var old = Ms(Start - TimeSpan.FromDays(1)); // a producer timestamp from yesterday cannot shorten the TTL
        await PublishAsync("t", new AppendRecord("a"u8.ToArray(), "a"u8.ToArray(), old), TimeSpan.FromMinutes(5));
        await PublishAsync("t", new AppendRecord("b"u8.ToArray(), "b"u8.ToArray(), old), TimeSpan.FromMinutes(5));
        var member = await _host.JoinAsync("g");

        _time.Advance(TimeSpan.FromMinutes(5) - TimeSpan.FromMilliseconds(1));
        var first = Assert.Single(member.PollOk(max: 1)); // one millisecond before its expiry: delivered
        Assert.Equal(("a", old), (first.Text(), first.Message.Timestamp));
        _time.Advance(TimeSpan.FromMilliseconds(1));
        Assert.Empty(member.PollOk()); // at its expiry: expired
        await Runtime.PumpDeadLettersAsync();
        Assert.Equal(["b"], (await _host.LettersAsync("g", "t")).Select(l => Encoding.UTF8.GetString(l.Original.Value!)));
    }

    // ---- When it is checked ----

    [Fact]
    public async Task A_retry_is_checked_again_and_a_message_that_expires_while_it_waits_is_dead_lettered_with_its_attempts()
    {
        await _host.CreateTopicAsync("t", 1);
        await _host.CreateGroupAsync("g", topics: ["t"]);
        await PublishAsync("t", Text("retry me", "k"), TimeSpan.FromMinutes(5));
        var member = await _host.JoinAsync("g");

        var first = Assert.Single(member.PollOk());
        Assert.True((await member.NackAsync(first, TimeSpan.FromMinutes(10), "busy")).IsSuccess);
        _time.Advance(Tick * 10);
        Assert.Empty(member.PollOk());
        await Runtime.PumpDeadLettersAsync();

        var letter = Assert.Single(await _host.LettersAsync("g", "t"));
        Assert.Equal((FailureKind.Expired, 2), (letter.Reason, letter.Attempts)); // it expired at its second attempt
    }

    [Fact]
    public async Task An_expired_message_does_not_park_its_key_whose_next_message_is_delivered_at_once()
    {
        await _host.CreateTopicAsync("t", 1);
        await _host.CreateGroupAsync("g", topics: ["t"]);
        await PublishAsync("t", Text("stale", "k"), TimeSpan.FromMinutes(1));
        await PublishAsync("t", Text("fresh", "k"));
        var member = await _host.JoinAsync("g");

        _time.Advance(Tick * 2);
        Assert.Equal(["fresh"], member.PollOk().Select(d => d.Text()));
        await Runtime.PumpDeadLettersAsync();
        Assert.Empty(Runtime.Parked);
        Assert.Equal(["stale"], (await _host.LettersAsync("g", "t")).Select(l => Encoding.UTF8.GetString(l.Original.Value!)));
    }

    [Fact]
    public async Task A_held_message_that_expires_while_its_key_is_parked_is_dead_lettered_when_the_key_is_released()
    {
        await _host.CreateTopicAsync("t", 1);
        await _host.CreateGroupAsync("g", topics: ["t"]);
        await PublishAsync("t", Text("poison", "k"));
        await PublishAsync("t", Text("held", "k"), TimeSpan.FromMinutes(5));
        var member = await _host.JoinAsync("g");
        for (var attempt = 0; attempt < 5; attempt++)
            Assert.True((await member.NackAsync(Assert.Single(member.PollOk()), TimeSpan.Zero, "bad")).IsSuccess);
        await Runtime.PumpDeadLettersAsync();
        Assert.Single(Runtime.Parked);

        _time.Advance(Tick * 10); // the held message expires while the key is parked
        await _host.DlqOkAsync(c => c.HandleAsync(new ReleaseKey("g", DeadLetterTarget.Topic("t"), "k"u8.ToArray())));
        Assert.Empty(member.PollOk());
        await Runtime.PumpDeadLettersAsync();

        Assert.Equal(
            [("poison", FailureKind.Nack), ("held", FailureKind.Expired)],
            (await _host.LettersAsync("g", "t")).Select(l => (Encoding.UTF8.GetString(l.Original.Value!), l.Reason)));
    }

    [Fact]
    public async Task An_operator_redrive_ignores_ttl()
    {
        await _host.CreateTopicAsync("t", 1);
        await _host.CreateGroupAsync("g", topics: ["t"]);
        await PublishAsync("t", Text("late quote", "q"), TimeSpan.FromMinutes(1));
        var member = await _host.JoinAsync("g");
        _time.Advance(Tick * 5);
        Assert.Empty(member.PollOk());
        await Runtime.PumpDeadLettersAsync();
        var letter = Assert.Single(await _host.LettersAsync("g", "t"));

        await _host.RedriveAsync("g", "t", new DeadLetterFilter { DeadLetterIds = [letter.Id] });
        var redriven = Assert.Single(member.PollOk()); // long expired, but an operator asked for it
        Assert.Equal(("late quote", letter.Id), (redriven.Text(), redriven.Redrive?.DeadLetterId));
    }

    [Fact]
    public async Task Ttl_is_enforced_for_consumer_groups_only_a_reader_still_reads_an_expired_record()
    {
        await _host.CreateTopicAsync("t", 1);
        await PublishAsync("t", Text("x"), TimeSpan.FromMinutes(1));
        _time.Advance(Tick * 10);

        var reader = (await _host.Get<MessageBroker>().OpenReaderAsync("t"))!;
        var record = Assert.Single(TopicTestKit.ReadAtLeast(reader, 1));
        Assert.Equal("x", record.Record.Value());
    }

    [Fact]
    public async Task An_expired_cause_round_trips_in_the_offsets_value_as_cause_byte_3_in_version_2()
    {
        var id = Guid.Parse("01938c2e-0000-7000-8000-00000000abcd");
        var snapshot = new OffsetSnapshot(3, 99, [])
        {
            Parks = [new ParkEntry("k"u8.ToArray(), null, 8, ParkState.Pending, id, 9, new StoredCause(FailureKind.Expired, 1, 1235, null))],
        };

        var encoded = OffsetRecord.EncodeValue(snapshot);
        var decoded = OffsetRecord.DecodeValue(encoded);

        Assert.Equal(OffsetRecord.ValueVersion2, encoded[0]); // the value format stays version 2
        Assert.Equal(snapshot.Parks[0].Cause, decoded.Parks[0].Cause);
        Assert.Equal("EXPIRED", DeadLetterFormat.Code(FailureKind.Expired));
        Assert.Equal(FailureKind.Expired, DeadLetterFormat.ParseCode("EXPIRED"));
    }

    // ---- The settings ----

    [Fact]
    public async Task Topic_and_queue_ttls_are_rows_that_ChangeTopic_and_ChangeQueue_set_change_and_remove()
    {
        await using (var scope = _host.Scope(TopicTestKit.Actor))
        {
            var commands = scope.Get<TopicCommands>();
            Assert.Equal(TopicErrorCode.InvalidTtl, (await commands.HandleAsync(new CreateTopic("bad", Ttl: TimeSpan.Zero))).Error.Code);
            Assert.Equal(TopicErrorCode.InvalidTtl, (await commands.HandleAsync(new CreateTopic("bad", Ttl: TimeSpan.FromTicks(5)))).Error.Code);
            Assert.True((await commands.HandleAsync(new CreateTopic("t", Ttl: TimeSpan.FromMinutes(10)))).IsSuccess);
            Assert.Equal(600_000L, (await scope.Db().TopicTtls.AsNoTracking().SingleAsync()).TtlMs);

            var changed = await commands.HandleAsync(new ChangeTopic("t", Ttl: new TtlChange.Set(TimeSpan.FromMinutes(2))));
            Assert.Equal(120_000L, changed.Value.TtlMs);
            Assert.Equal(120_000L, (await scope.Db().TopicTtls.AsNoTracking().SingleAsync()).TtlMs);
            await PublishAsync("t", Text("x"));
            Assert.Equal(Ms(AtTick(2)), await PublishedExpiryAsync("t"));

            Assert.Null((await commands.HandleAsync(new ChangeTopic("t", Ttl: new TtlChange.Remove()))).Value.TtlMs);
            Assert.Empty(await scope.Db().TopicTtls.AsNoTracking().ToListAsync());
            await PublishAsync("t", Text("y"));
            Assert.Null(await PublishedExpiryAsync("t"));
        }

        Assert.True((await _host.ExchangeAsync(c => c.HandleAsync(new DeclareQueue("q", Ttl: TimeSpan.FromMinutes(4))))).IsSuccess);
        Assert.True((await _host.ExchangeAsync(c => c.HandleAsync(new ChangeQueue("q", new TtlChange.Set(TimeSpan.FromMinutes(1)))))).IsSuccess);
        await _host.PublishOkAsync("", "q", "z");
        Assert.Equal(Ms(AtTick(1)), await PointerExpiryAsync("q"));
        Assert.Equal(ExchangeErrorCode.InvalidTtl, (await _host.ExchangeAsync(c => c.HandleAsync(new ChangeQueue("q", new TtlChange.Set(TimeSpan.Zero))))).Error.Code);

        Assert.True((await _host.ExchangeAsync(c => c.HandleAsync(new DeleteQueue("q")))).IsSuccess);
        await using var read = _host.Scope();
        Assert.Empty(await read.Db().TopicTtls.AsNoTracking().ToListAsync()); // deleting the queue (and its topic) removes its TTL row
    }

    [Fact]
    public async Task A_producer_cannot_set_a_reserved_header_on_a_topic_or_an_exchange()
    {
        await _host.CreateTopicAsync("t", 1);
        await _host.DeclareQueueAsync("q");
        foreach (var name in new[] { "__ttl.expires-at", "__lane", "__lane.x", "__delay.released-from" })
        {
            var record = Text("x") with { Headers = [new RecordHeader(name, new byte[8])] };
            var topic = await _host.Get<MessageBroker>().PublishAsync("t", [record]);
            Assert.Equal(PublishErrorCode.ReservedHeader, topic.Error.Code);
            var exchange = await _host.ExchangeAsync(c => c.HandleAsync(new PublishToExchange("", "q", record)));
            Assert.Equal(ExchangeErrorCode.ReservedHeader, exchange.Error.Code);
        }

        var allowed = Text("x") with { Headers = [new RecordHeader("__dlq.reason", []), new RecordHeader("ttl", [])] };
        Assert.True((await _host.Get<MessageBroker>().PublishAsync("t", [allowed])).IsSuccess);
        Assert.Equal(PublishErrorCode.InvalidTtl, (await _host.Get<MessageBroker>().PublishAsync("t", [Text("x")], options: new PublishOptions(TimeSpan.FromMinutes(-1)))).Error.Code);
    }
}
