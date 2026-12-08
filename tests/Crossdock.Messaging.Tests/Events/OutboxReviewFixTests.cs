using System.Collections.Concurrent;
using System.Data.Common;
using Crossdock.Contracts.Messaging;
using Crossdock.Contracts.Wire;
using Crossdock.Eventing;
using Crossdock.Eventing.Inbox;
using Crossdock.Eventing.Outbox;
using Crossdock.Eventing.Wire;
using Crossdock.Messaging.Groups;
using Crossdock.Messaging.Groups.DeadLetters;
using Crossdock.Messaging.Groups.Replay;
using Crossdock.Messaging.Tests.Groups;
using Microsoft.Data.Sqlite;
using Microsoft.EntityFrameworkCore;
using Microsoft.EntityFrameworkCore.Diagnostics;
using Microsoft.Extensions.DependencyInjection;
using Microsoft.Extensions.Hosting;
using static Crossdock.Messaging.Tests.Events.EventsHost;

namespace Crossdock.Messaging.Tests.Events;

/// <summary>
/// The fixes from MSG 9's review: every delivered copy's queue position is recorded and pruning waits for all of them;
/// a dispatcher that meets an exception holds only that aggregate and never republishes what the broker has; a handler
/// runner survives any failure; a handler is registered once; doubles keep their exact bits; and redriven copies prune.
/// </summary>
public sealed class OutboxReviewFixTests
{
    // ---- Bug 1: every copy's position is recorded ----

    [Fact]
    public async Task A_message_delivered_twice_is_kept_in_the_inbox_while_any_copy_is_retained_and_a_rewind_to_that_copy_runs_no_effect_twice()
    {
        var probe = new RecordingProbe();
        await using var host = await EventsHost.StartAsync(new EventsHostOptions
        {
            Probe = probe,
            Settings = new Dictionary<string, string?> { ["consumer:Inbox:PruneGrace"] = "00:00:00.001" }, // a 1 ms grace: positions alone decide (InboxPruneGraceTests covers the grace)
        });
        var order = Guid.CreateVersion7();
        await host.PlaceOrderAsync(order, "SKU-1", 4);
        await EventuallyAsync(() => probe.Handled.Count == 1, "the first copy handled at offset 0");

        // The second copy (a republish after a crash between the broker's ack and the outbox delete) lands in a new segment.
        var log = OutboxBehaviourTests.QueueLog(host);
        Assert.True(log.Roll());
        Assert.True((await host.Get<IEventPublisher>().PublishAsync(probe.Published.Single())).IsSuccess);
        await EventuallyAsync(() => probe.Duplicates.Count == 1, "the second copy skipped at offset 1");
        Assert.Equal((0L, 1L), (probe.Handled.Single().QueueOffset, probe.Duplicates.Single().QueueOffset));

        // Retention deletes the segment of the first copy: the log starts at the second copy, which is still retained.
        await ExpireClosedSegmentsAsync(log);
        Assert.Equal(1, log.LogStartOffset);
        await host.ReserveRunner().PruneAsync();
        Assert.Equal(1, await host.InboxCountAsync());
        var positions = await host.ConsumerAsync(db => db.Set<InboxMessagePosition>().ToListAsync());
        Assert.Equal([1L], positions.Select(p => p.QueueOffset)); // the first copy's position is out of reach: it went alone
        Assert.All(positions, p => Assert.Equal(probe.Handled.Single().MessageId, p.MessageId));

        // A rewind delivers the second copy again: the inbox still has the message, so the handler does not run again.
        await RewindToEarliestAsync(host);
        await EventuallyAsync(() => probe.Duplicates.Count == 2, "the rewound copy skipped by the inbox");
        Assert.Single(probe.Handled);
        Assert.Single(await host.ReceiptsAsync());
        Assert.Equal(4, (await host.ConsumerAsync(db => db.Stock.SingleAsync())).Reserved);

        // Once the second copy's segment is deleted too, nothing can deliver the message again: it is pruned.
        Assert.True(log.Roll());
        await ExpireClosedSegmentsAsync(log);
        Assert.Equal(2, log.LogStartOffset);
        Assert.Equal(1, await host.ReserveRunner().PruneAsync());
        Assert.Equal(0, await host.InboxCountAsync());
        Assert.Equal(0, await host.ConsumerAsync(db => db.Set<InboxMessagePosition>().CountAsync()));
    }

    [Fact]
    public async Task A_copy_delivered_from_a_split_child_keeps_the_message_after_its_parent_is_gone_and_a_rewind_runs_no_effect_twice()
    {
        var probe = new RecordingProbe();
        await using var host = await EventsHost.StartAsync(new EventsHostOptions { Probe = probe });
        var order = Guid.CreateVersion7();
        await host.PlaceOrderAsync(order, "SKU-1", 3);
        await EventuallyAsync(() => probe.Handled.Count == 1, "the first copy handled in the parent partition");

        var topic = host.Get<Crossdock.Messaging.Exchanges.ExchangeBroker>().FindQueue(ReserveQueue)!.Topic;
        var parent = Assert.Single(topic.Layout.Active).Id;
        await using (var scope = host.Scope(ExchangeTestKit.Actor))
        {
            var split = await scope.Get<Crossdock.Messaging.Topics.TopicCommands>().HandleAsync(new Crossdock.Messaging.Topics.SplitPartition(topic.Name, parent));
            Assert.True(split.IsSuccess, split.IsFailure ? split.Error.Message : null);
        }

        Assert.True((await host.Get<IEventPublisher>().PublishAsync(probe.Published.Single())).IsSuccess);
        await EventuallyAsync(() => probe.Duplicates.Count == 1, "the second copy skipped in a child partition");
        Assert.NotEqual(parent, probe.Duplicates.Single().QueuePartitionId);

        // Retention deletes the parent's records: the first copy can never be delivered again, the second still can.
        var parentLog = topic.Handle(parent)!.Log!;
        parentLog.Roll(); // the split sealed it: its records may already be in a closed segment
        await ExpireClosedSegmentsAsync(parentLog);
        Assert.Equal(1, parentLog.LogStartOffset);
        await host.ReserveRunner().PruneAsync();
        Assert.Equal(1, await host.InboxCountAsync());

        await RewindToEarliestAsync(host);
        await EventuallyAsync(() => probe.Duplicates.Count == 2, "the rewound child copy skipped by the inbox");
        Assert.Single(probe.Handled);
        Assert.Equal(3, (await host.ConsumerAsync(db => db.Stock.SingleAsync())).Reserved);
    }

    // ---- Bug 2: the dispatcher holds only the aggregate that met an exception ----

    [Fact]
    public async Task A_publish_that_throws_holds_only_its_aggregate_other_aggregates_go_on_and_events_the_broker_has_are_not_published_again()
    {
        var probe = new RecordingProbe();
        var blocked = Guid.CreateVersion7();
        var failing = 1;
        await using var host = await EventsHost.StartAsync(new EventsHostOptions
        {
            Probe = probe,
            WrapPublisher = inner => new ThrowingPublisher(inner, e => e.AggregateId == blocked && e.AggregateSequence == 2 && Volatile.Read(ref failing) == 1),
        });
        await EventuallyAsync(() => OutboxKillTests.RoutableAsync(host), "the handler subscribed");
        var free = Guid.CreateVersion7();
        var first = Guid.Empty;
        await using (var scope = host.Scope(Clerk)) // one commit: the dispatcher meets both aggregates in one pass
        {
            var writer = scope.Get<OutboxWriter<TestProducerDbContext>>();
            first = await writer.AddAsync(new TestOrderPlaced(blocked, "BLOCKED-1", 1));
            await writer.AddAsync(new TestOrderPlaced(blocked, "BLOCKED-2", 1));
            await writer.AddAsync(new TestOrderPlaced(free, "FREE-1", 1));
            await scope.Get<TestProducerDbContext>().SaveChangesAsync();
        }

        await EventuallyAsync(() => probe.Held.Count >= 3, "the blocked aggregate held three times in a row");
        await EventuallyAsync(() => probe.Handled.Count == 2, "the free aggregate and the blocked aggregate's first event handled");
        Assert.All(probe.Held, h => Assert.Equal((blocked, EventPublishErrorCode.Unavailable), (h.AggregateId, h.Code)));
        Assert.Equal([TimeSpan.FromMilliseconds(100), TimeSpan.FromMilliseconds(200), TimeSpan.FromMilliseconds(400)], probe.Held.Take(3).Select(h => h.Backoff));
        Assert.Equal(1, probe.Published.Count(e => e.MessageId == first)); // its row was deleted although the next publish threw
        Assert.Equal([2L], await host.ProducerAsync(db => db.Set<OutboxMessage>().Where(m => m.AggregateId == blocked).Select(m => m.AggregateSequence).ToListAsync()));
        Assert.Contains(blocked, host.Dispatcher().Held);

        Volatile.Write(ref failing, 0);
        await EventuallyAsync(() => probe.Handled.Count == 3, "the held event handled once the publish works");
        Assert.Equal(["BLOCKED-1", "BLOCKED-2"], (await host.ReceiptsAsync()).Where(r => r.OrderId == blocked).Select(r => r.Sku));
        Assert.Empty(probe.Duplicates);
    }

    [Fact]
    public async Task A_hold_whose_aggregate_has_no_events_left_is_dropped_and_the_dispatcher_does_not_spin()
    {
        var probe = new RecordingProbe();
        var recorder = new OutboxRulesTests.EventsSqlRecorder();
        var held = Guid.CreateVersion7();
        await using var host = await EventsHost.StartAsync(new EventsHostOptions
        {
            Probe = probe,
            Consumer = false,
            ExtraInterceptors = [recorder],
            Settings = new Dictionary<string, string?>
            {
                ["producer:Outbox:PollInterval"] = "01:00:00",
                ["producer:Outbox:InitialBackoff"] = "00:00:00.5000000",
            },
            WrapPublisher = inner => new FailingPublisher(inner, _ => new EventPublishError(EventPublishErrorCode.Unavailable, "down")),
        });
        await host.PlaceOrderAsync(held, "SKU-1", 1);
        await EventuallyAsync(() => probe.Held.Count == 1, "the aggregate held");

        // Another instance published and deleted the aggregate's events meanwhile: the hold has nothing left to wait for.
        await host.ProducerAsync(db => db.Set<OutboxMessage>().Where(m => m.AggregateId == held).ExecuteDeleteAsync());
        await Task.Delay(1500); // the hold ends and one pass finds nothing

        recorder.Clear();
        await Task.Delay(500);
        var passes = recorder.Statements.Count(s => s.Database == "producer.db" && s.Sql.Contains("outbox_messages", StringComparison.Ordinal));
        Assert.True(passes <= 2, $"the dispatcher read the outbox {passes} times in 500 ms with nothing to do");
        Assert.Empty(host.Dispatcher().Held);
    }

    // ---- Bug 3: a handler runner survives any failure ----

    [Fact]
    public async Task A_handler_runner_whose_database_fails_backs_off_keeps_the_host_running_and_handles_the_event_once_it_recovers()
    {
        var probe = new RecordingProbe();
        var failing = new FailingConsumerTransactions();
        await using var host = await EventsHost.StartAsync(new EventsHostOptions { Probe = probe, ExtraInterceptors = [failing] });
        await EventuallyAsync(() => OutboxKillTests.RoutableAsync(host), "the handler subscribed");

        failing.Remaining = 3;
        await host.PlaceOrderAsync(Guid.CreateVersion7(), "SKU-1", 2);
        await EventuallyAsync(() => probe.Handled.Count == 1, "handled once the database works again");

        Assert.Equal(3, failing.Thrown);
        Assert.False(host.Get<IHostApplicationLifetime>().ApplicationStopping.IsCancellationRequested);
        Assert.False(host.ReserveRunner().ExecuteTask!.IsCompleted);
        Assert.Single(await host.ReceiptsAsync());
        Assert.Empty(probe.Failures); // an infrastructure failure is not a handler failure: no attempt was used up
    }

    [Fact]
    public async Task A_handler_runner_whose_subscription_throws_leaves_and_joins_again_and_keeps_handling()
    {
        var probe = new RecordingProbe();
        ThrowingPollSubscriber? subscriber = null;
        await using var host = await EventsHost.StartAsync(new EventsHostOptions { Probe = probe, WrapSubscriber = inner => subscriber = new ThrowingPollSubscriber(inner) });
        await EventuallyAsync(() => OutboxKillTests.RoutableAsync(host), "the handler subscribed");
        await EventuallyAsync(() => subscriber!.Subscriptions == 1, "the first subscription complete");

        subscriber!.ThrowNext = 2;
        await EventuallyAsync(() => subscriber.Subscriptions >= 2 && Volatile.Read(ref subscriber.ThrowNext) == 0, "the runner joined again");
        await host.PlaceOrderAsync(Guid.CreateVersion7(), "SKU-1", 1);
        await EventuallyAsync(() => probe.Handled.Count == 1, "handled after joining again");
        Assert.False(host.Get<IHostApplicationLifetime>().ApplicationStopping.IsCancellationRequested);
    }

    // ---- Bug 4: a handler is registered once ----

    [Fact]
    public void A_second_handler_with_the_same_module_and_handler_name_or_the_same_event_and_handler_class_is_refused_at_registration()
    {
        var services = new ServiceCollection();
        services.AddEventHandler<TestConsumerDbContext, TestOrderPlaced, ReserveStockHandler>(ConsumerModule, ProducerModule);

        var twice = Assert.Throws<InvalidOperationException>(() => services.AddEventHandler<TestConsumerDbContext, TestOrderPlaced, ReserveStockHandler>(ConsumerModule, ProducerModule));
        Assert.Contains("'consumer.reserve-stock'", twice.Message, StringComparison.Ordinal);

        var sameName = Assert.Throws<InvalidOperationException>(() => services.AddEventHandler<TestConsumerDbContext, TestShipmentPlanned, SameNameHandler>(ConsumerModule, ProducerModule));
        Assert.Contains("'consumer.reserve-stock'", sameName.Message, StringComparison.Ordinal);

        var otherModule = Assert.Throws<InvalidOperationException>(() => services.AddEventHandler<TestConsumerDbContext, TestOrderPlaced, ReserveStockHandler>("billing", ProducerModule));
        Assert.Contains(nameof(ReserveStockHandler), otherModule.Message, StringComparison.Ordinal);

        services.AddEventHandler<TestConsumerDbContext, TestShipmentPlanned, RecordShipmentHandler>(ConsumerModule, ProducerModule); // another name: fine
        services.AddEventHandler<TestConsumerDbContext, TestShipmentPlanned, SameNameHandler>("billing", ProducerModule); // the same name in another module: fine
    }

    // ---- Risk 5: doubles keep their exact bits ----

    [Fact]
    public async Task Every_double_including_NaN_infinities_and_negative_zero_round_trips_through_the_outbox_byte_for_byte()
    {
        double[] values =
        [
            double.NaN, double.PositiveInfinity, double.NegativeInfinity, -0.0, 0.0, double.Epsilon, -double.Epsilon, double.MaxValue, double.MinValue, 1.5, -2.25, 3.0,
            BitConverter.Int64BitsToDouble(0x7FF8_0000_0000_1234), // a quiet NaN with a payload
            BitConverter.Int64BitsToDouble(unchecked((long)0xFFF0_0000_0000_0001)), // a signalling NaN with the sign bit set
        ];
        var published = new ConcurrentQueue<OutgoingEvent>();
        await using var host = await EventsHost.StartAsync(new EventsHostOptions
        {
            Consumer = false,
            WrapPublisher = inner => new FailingPublisher(inner, e =>
            {
                published.Enqueue(e);
                return new EventPublishError(EventPublishErrorCode.Unavailable, "kept for the test");
            }),
        });

        var written = values.Select(v => new TestReadingTaken(Guid.CreateVersion7(), v, [v, -v])).ToList();
        await using (var scope = host.Scope(Clerk))
        {
            var writer = scope.Get<OutboxWriter<TestProducerDbContext>>();
            foreach (var reading in written)
                await writer.AddAsync(reading);
            await scope.Get<TestProducerDbContext>().SaveChangesAsync();
        }

        await EventuallyAsync(() => published.Select(p => p.AggregateId).Distinct().Count() == written.Count, "every reading read back and published");
        foreach (var reading in written)
            Assert.Equal(WireMessages.Encode(reading), published.First(p => p.AggregateId == reading.AggregateId).Payload);
    }

    // ---- Risk 6: copies redriven from the dead-letter queue prune by the same rule ----

    [Fact]
    public async Task A_message_handled_from_a_redrive_is_pruned_once_the_dead_letter_queue_no_longer_holds_it()
    {
        var probe = new RecordingProbe();
        var poisoned = 1;
        var behaviour = new TestHandlerBehaviour { FailWith = (e, _) => e.Sku == "POISON" && Volatile.Read(ref poisoned) == 1 ? new InvalidOperationException("poison") : null };
        await using var host = await EventsHost.StartAsync(new EventsHostOptions
        {
            Probe = probe,
            Behaviour = behaviour,
            Settings = new Dictionary<string, string?> { ["consumer:Inbox:MaxAttempts"] = "1", ["consumer:Inbox:PruneGrace"] = "00:00:00.001" }, // a 1 ms grace: positions alone decide
        });
        await host.PlaceOrderAsync(Guid.CreateVersion7(), "POISON", 1);
        await EventuallyAsync(async () => (await OutboxDoneWhenTests.DeadLettersAsync(host)).Count == 1, "the event dead-lettered"); // listed once audited

        Volatile.Write(ref poisoned, 0);
        await using (var scope = host.Scope(ExchangeTestKit.Actor))
        {
            var redriven = await scope.Get<DeadLetterCommands>().HandleAsync(new RedriveDeadLetters(ReserveQueue, DeadLetterTarget.Queue(ReserveQueue), DeadLetterFilter.All));
            Assert.True(redriven.IsSuccess, redriven.IsFailure ? redriven.Error.Message : null);
        }

        await EventuallyAsync(() => probe.Handled.Count == 1, "the redriven event handled");
        var group = (await host.Get<GroupRegistry>().FindAsync(ReserveQueue))!;
        var dlq = Assert.Single(await host.Get<DeadLetterQueues>().OfGroupAsync(group.Id));
        Assert.Equal(dlq.PartitionId, probe.Handled.Single().QueuePartitionId); // a redriven copy comes from its dead-letter queue position

        var runner = host.ReserveRunner();
        await runner.PruneAsync();
        Assert.Equal(1, await host.InboxCountAsync()); // the dead-letter queue still holds the letter: it can be redriven again

        Assert.True(dlq.Log.Roll());
        await ExpireClosedSegmentsAsync(dlq.Log);
        Assert.True(dlq.Log.LogStartOffset >= 1);

        await runner.PruneAsync();
        Assert.Equal(0, await host.InboxCountAsync());
    }

    // ---- Helpers ----

    /// <summary>Deletes every closed segment of the log by age (retention 1 ms), as the cleaner would.</summary>
    internal static async Task ExpireClosedSegmentsAsync(Crossdock.Messaging.Storage.PartitionLog log)
    {
        var config = log.Config;
        log.Reconfigure(config with { RetentionMs = 1 });
        await Task.Delay(20);
        log.ApplyRetention();
        log.Reconfigure(config);
    }

    private static async Task RewindToEarliestAsync(MessagingTestHost host)
    {
        await using var scope = host.Scope(ExchangeTestKit.Actor);
        var rewound = await scope.Get<ReplayCommands>().HandleAsync(new RewindGroup(ReserveQueue, new SubscriptionTarget.Queue(ReserveQueue), new RewindTo.Earliest()));
        Assert.True(rewound.IsSuccess, rewound.IsFailure ? rewound.Error.Message : null);
    }

    /// <summary>Another handler class that claims the reserve-stock handler's name.</summary>
    internal sealed class SameNameHandler : IEventHandler<TestShipmentPlanned>
    {
        public static string HandlerName => "reserve-stock";

        public Task HandleAsync(TestShipmentPlanned @event, EventContext context, CancellationToken cancellationToken) => Task.CompletedTask;
    }

    /// <summary>A publisher that throws (rather than returning an error) for some events.</summary>
    private sealed class ThrowingPublisher(IEventPublisher inner, Func<OutgoingEvent, bool> @throw) : IEventPublisher
    {
        public Task<Contracts.Result<EventPublished, EventPublishError>> PublishAsync(OutgoingEvent @event, CancellationToken cancellationToken = default) =>
            @throw(@event) ? throw new InvalidOperationException("the publisher broke") : inner.PublishAsync(@event, cancellationToken);
    }

    /// <summary>Fails the consumer context's next <see cref="Remaining"/> transactions as a locked database would.</summary>
    private sealed class FailingConsumerTransactions : DbTransactionInterceptor
    {
        private int _thrown;

        public int Remaining;

        public int Thrown => Volatile.Read(ref _thrown);

        public override ValueTask<InterceptionResult<DbTransaction>> TransactionStartingAsync(
            DbConnection connection, TransactionStartingEventData eventData, InterceptionResult<DbTransaction> result, CancellationToken cancellationToken = default)
        {
            Fail(eventData.Context);
            return ValueTask.FromResult(result);
        }

        public override InterceptionResult<DbTransaction> TransactionStarting(DbConnection connection, TransactionStartingEventData eventData, InterceptionResult<DbTransaction> result)
        {
            Fail(eventData.Context);
            return result;
        }

        private void Fail(DbContext? context)
        {
            if (context is TestConsumerDbContext && Interlocked.Decrement(ref Remaining) >= 0)
            {
                Interlocked.Increment(ref _thrown);
                throw new SqliteException("database is locked", 5);
            }

            Interlocked.CompareExchange(ref Remaining, 0, -1);
        }
    }

    /// <summary>A subscriber whose subscriptions' polls throw <see cref="ThrowNext"/> times, and which counts subscriptions.</summary>
    private sealed class ThrowingPollSubscriber(IEventSubscriber inner) : IEventSubscriber
    {
        private int _subscriptions;

        public int ThrowNext;

        public int Subscriptions => Volatile.Read(ref _subscriptions);

        public async Task<Contracts.Result<IEventSubscription, EventSubscribeError>> SubscribeAsync(EventSubscription subscription, CancellationToken cancellationToken = default)
        {
            var subscribed = await inner.SubscribeAsync(subscription, cancellationToken);
            if (subscribed.IsFailure)
                return subscribed;
            Interlocked.Increment(ref _subscriptions);
            return Contracts.Result<IEventSubscription, EventSubscribeError>.Success(new Throwing(subscribed.Value, this));
        }

        private sealed class Throwing(IEventSubscription inner, ThrowingPollSubscriber owner) : IEventSubscription
        {
            public Task<Contracts.Result<IReadOnlyList<EventDelivery>, EventSubscribeError>> PollAsync(int max, TimeSpan wait, CancellationToken cancellationToken = default)
            {
                var left = Volatile.Read(ref owner.ThrowNext);
                if (left > 0 && Interlocked.CompareExchange(ref owner.ThrowNext, left - 1, left) == left)
                    throw new IOException("the subscription broke");
                return inner.PollAsync(max, wait, cancellationToken);
            }

            public Task<Contracts.Result<bool, EventSubscribeError>> AckAsync(EventDelivery delivery, CancellationToken cancellationToken = default) => inner.AckAsync(delivery, cancellationToken);

            public Task<Contracts.Result<bool, EventSubscribeError>> NackAsync(EventDelivery delivery, string reason, bool retryable, CancellationToken cancellationToken = default) =>
                inner.NackAsync(delivery, reason, retryable, cancellationToken);

            public Task<Contracts.Result<IReadOnlyList<RedeliverablePosition>, EventSubscribeError>> RedeliverableFromAsync(CancellationToken cancellationToken = default) =>
                inner.RedeliverableFromAsync(cancellationToken);

            public Task<Contracts.Result<TimeSpan, EventSubscribeError>> QueueRetentionAsync(CancellationToken cancellationToken = default) => inner.QueueRetentionAsync(cancellationToken);

            public ValueTask DisposeAsync() => inner.DisposeAsync();
        }
    }
}

/// <summary>An event with doubles, for the exact-bits round trip.</summary>
public sealed record TestReadingTaken([property: WireField(1)] Guid AggregateId, [property: WireField(2)] double Value, [property: WireField(3)] IReadOnlyList<double> Samples) : IEvent
{
    public static string WireName => "test.reading-taken";

    public static ushort WireVersion => 1;

    public static string AggregateType => "test-meter";
}
