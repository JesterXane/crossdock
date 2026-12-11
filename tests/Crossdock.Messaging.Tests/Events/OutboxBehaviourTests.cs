using Crossdock.Wire.Events;
using Crossdock.Wire.Requests;
using Crossdock.Eventing.Inbox;
using Crossdock.Eventing.Outbox;
using Crossdock.Infrastructure.ChangeLog;
using Microsoft.EntityFrameworkCore;
using Microsoft.Extensions.DependencyInjection;
using Crossdock.Messaging.Tests.Groups;
using static Crossdock.Messaging.Tests.Events.EventsHost;

namespace Crossdock.Messaging.Tests.Events;

/// <summary>
/// MSG 9 beyond the "Done when": per-aggregate order, holds, the crash windows of the dispatcher and the runner, pruning,
/// the writer's checks and the change log of every outbox and inbox row.
/// </summary>
public sealed class OutboxBehaviourTests
{
    // ---- Order ----

    [Fact]
    public async Task Concurrent_writers_on_shared_aggregates_get_gapless_sequences_and_each_aggregate_is_handled_in_sequence_order()
    {
        const int writers = 4;
        const int perWriter = 15;
        var probe = new RecordingProbe();
        await using var host = await EventsHost.StartAsync(new EventsHostOptions { Probe = probe });
        Guid[] orders = [Guid.CreateVersion7(), Guid.CreateVersion7(), Guid.CreateVersion7()];
        var conflicts = 0;
        foreach (var order in orders)
            await host.PlaceOrderAsync(order, "FIRST", 1); // each aggregate's first event (two writers creating one aggregate's sequence row clash on its key)

        await Task.WhenAll(Enumerable.Range(0, writers).Select(w => Task.Run(async () =>
        {
            for (var i = 0; i < perWriter; i++)
            {
                var order = orders[(w + i) % orders.Length];
                while (true)
                {
                    try
                    {
                        await host.PlaceOrderAsync(order, $"W{w}-{i}", 1, newOrder: false);
                        break;
                    }
                    catch (DbUpdateConcurrencyException)
                    {
                        Interlocked.Increment(ref conflicts); // another writer took the sequence number: the unit of work runs again
                    }
                }
            }
        })));

        const int total = writers * perWriter + 3;
        await EventuallyAsync(() => probe.Handled.Count == total, $"all {total} events handled", 60);
        var receipts = await host.ReceiptsAsync(); // in the order the handler ran
        foreach (var order in orders)
        {
            var sequences = receipts.Where(r => r.OrderId == order).Select(r => r.Sequence).ToList();
            Assert.Equal(Enumerable.Range(1, sequences.Count).Select(n => (long)n), sequences); // gapless, and handled in order
        }

        Assert.Equal(total, receipts.Count);
        Assert.Equal(total, await host.ProducerAsync(db => db.Set<OutboxAggregateSequence>().SumAsync(s => s.LastSequence)));
        Assert.Equal(0, await host.OutboxCountAsync());
        _ = conflicts; // how many units of work ran again depends on the timing
    }

    [Fact]
    public async Task Two_instances_of_a_handler_share_its_queue_once_it_has_split_and_each_aggregate_stays_in_order()
    {
        var probe = new RecordingProbe();
        InstanceRecordingSubscriber? recording = null;
        await using var host = await EventsHost.StartAsync(new EventsHostOptions { Probe = probe, WrapSubscriber = inner => recording = new InstanceRecordingSubscriber(inner) });
        await EventuallyAsync(() => OutboxKillTests.RoutableAsync(host), "the first instance subscribed");

        // The handler's queue: the default partitions with auto-scaling on, split here as the auto-scaler would under load.
        var queue = host.Get<Crossdock.Messaging.Exchanges.ExchangeBroker>().FindQueue(ReserveQueue)!.Topic;
        Assert.NotNull(queue.Definition.Autoscale);
        await using (var scope = host.Scope(ExchangeTestKit.Actor))
        {
            var split = await scope.Get<Crossdock.Messaging.Topics.TopicCommands>().HandleAsync(new Crossdock.Messaging.Topics.SplitPartition(queue.Name, Assert.Single(queue.Layout.Active).Id));
            Assert.True(split.IsSuccess, split.IsFailure ? split.Error.Message : null);
        }

        Assert.Equal(2, queue.Layout.Active.Count);

        // A second instance of the same handler (another app instance): another member of the handler's consumer group.
        var second = ActivatorUtilities.CreateInstance<InboxHandlerRunner<TestConsumerDbContext, TestOrderPlaced, ReserveStockHandler>>(host.Services);
        await second.StartAsync(CancellationToken.None);
        try
        {
            await EventuallyAsync(() => recording!.ByInstance.Count == 2, "the second instance subscribed");
            var orders = Enumerable.Range(0, 24).Select(_ => Guid.CreateVersion7()).ToList();
            const int perOrder = 4;
            for (var round = 0; round < perOrder; round++)
            {
                foreach (var order in orders)
                    await host.PlaceOrderAsync(order, $"R{round}", 1, newOrder: false);
            }

            const int total = 24 * perOrder;
            await EventuallyAsync(() => probe.Handled.Count == total, $"all {total} events handled", 60);
            var perInstance = recording!.ByInstance.OrderBy(i => i.Key).Select(i => i.Value.Select(d => d.MessageId).Distinct().Count()).ToList();
            Assert.All(perInstance, count => Assert.True(count > 0, $"an instance got no work: {string.Join(", ", perInstance)}"));

            var receipts = await host.ReceiptsAsync(); // in the order the handler ran, across both instances
            foreach (var order in orders)
                Assert.Equal([1L, 2, 3, 4], receipts.Where(r => r.OrderId == order).Select(r => r.Sequence));
            Assert.Equal(total, receipts.Count);
        }
        finally
        {
            await second.StopAsync(CancellationToken.None);
            second.Dispose();
        }
    }

    [Fact]
    public async Task Two_writers_that_read_the_same_sequence_conflict_and_the_second_commits_nothing()
    {
        await using var host = await EventsHost.StartAsync(new EventsHostOptions { Dispatcher = false });
        var order = Guid.CreateVersion7();
        await host.PlaceOrderAsync(order, "SKU-1", 1);

        await using var a = host.Scope(Clerk);
        await using var b = host.Scope(Clerk);
        await a.Get<OutboxWriter<TestProducerDbContext>>().AddAsync(new TestOrderPlaced(order, "SKU-A", 1));
        await b.Get<OutboxWriter<TestProducerDbContext>>().AddAsync(new TestOrderPlaced(order, "SKU-B", 1));
        await a.Get<TestProducerDbContext>().SaveChangesAsync();
        await Assert.ThrowsAsync<DbUpdateConcurrencyException>(() => b.Get<TestProducerDbContext>().SaveChangesAsync());

        var rows = await host.ProducerAsync(db => db.Set<OutboxMessage>().OrderBy(m => m.AggregateSequence).Select(m => m.AggregateSequence).ToListAsync());
        Assert.Equal([1L, 2L], rows);
        Assert.Equal(2, await host.ProducerAsync(db => db.Set<OutboxAggregateSequence>().Where(s => s.AggregateId == order).Select(s => s.LastSequence).SingleAsync()));
    }

    // ---- Wake-up and options ----

    [Fact]
    public async Task A_commit_wakes_the_dispatcher_at_once_without_waiting_for_the_poll_interval()
    {
        var probe = new RecordingProbe();
        await using var host = await EventsHost.StartAsync(new EventsHostOptions
        {
            Probe = probe,
            Settings = new Dictionary<string, string?> { ["producer:Outbox:PollInterval"] = "01:00:00" }, // no polling within the test
        });
        await EventuallyAsync(() => OutboxKillTests.RoutableAsync(host), "the handler subscribed");
        await Task.Delay(200); // the dispatcher's first pass (at startup) is over: it now waits for a commit or an hour

        await host.PlaceOrderAsync(Guid.CreateVersion7(), "SKU-1", 1); // SaveChanges with no explicit transaction
        await EventuallyAsync(() => probe.Handled.Count == 1, "published on the commit's signal", seconds: 20);

        await using (var scope = host.Scope(Clerk)) // an explicit transaction signals when it commits
        {
            var db = scope.Get<TestProducerDbContext>();
            await using var transaction = await db.Database.BeginTransactionAsync();
            var order = Guid.CreateVersion7();
            db.Orders.Add(new TestOrder { Id = order, Sku = "SKU-2", Quantity = 1 });
            await scope.Get<OutboxWriter<TestProducerDbContext>>().AddAsync(new TestOrderPlaced(order, "SKU-2", 1));
            await db.SaveChangesAsync();
            await transaction.CommitAsync();
        }

        await EventuallyAsync(() => probe.Handled.Count == 2, "published on the transaction's commit", seconds: 20);
    }

    [Fact]
    public async Task The_most_attempts_of_a_handler_come_from_its_modules_inbox_settings()
    {
        var probe = new RecordingProbe();
        var behaviour = new TestHandlerBehaviour { FailWith = (_, _) => new InvalidOperationException("always") };
        await using var host = await EventsHost.StartAsync(new EventsHostOptions
        {
            Probe = probe,
            Behaviour = behaviour,
            Settings = new Dictionary<string, string?> { ["consumer:Inbox:MaxAttempts"] = "2" },
        });
        await host.PlaceOrderAsync(Guid.CreateVersion7(), "SKU-1", 1);

        await EventuallyAsync(async () => probe.Failures.Count == 2 && (await OutboxDoneWhenTests.DeadLettersAsync(host)).Count == 1, "dead-lettered after 2 attempts");
        Assert.Equal(2, Assert.Single(await OutboxDoneWhenTests.DeadLettersAsync(host)).Attempts);
    }

    [Fact]
    public async Task The_event_bus_refuses_invalid_publishes_and_subscriptions()
    {
        await using var host = await EventsHost.StartAsync(new EventsHostOptions { Producer = false, Consumer = false });
        var bus = host.Get<IEventPublisher>();
        var good = new OutgoingEvent("orders", Guid.CreateVersion7(), "order-placed", Guid.CreateVersion7(), 1, DateTimeOffset.UnixEpoch, Guid.NewGuid(), [1]);
        Assert.Equal(EventPublishErrorCode.Invalid, (await bus.PublishAsync(good with { Payload = [] })).Error.Code);
        Assert.Equal(EventPublishErrorCode.Invalid, (await bus.PublishAsync(good with { SourceModule = "Orders Module" })).Error.Code);
        Assert.Equal(EventPublishErrorCode.Invalid, (await bus.PublishAsync(good with { EventName = "" })).Error.Code);
        Assert.Equal(EventPublishErrorCode.NoRoute, (await bus.PublishAsync(good)).Error.Code); // valid, but nobody reads it

        var subscriber = host.Get<IEventSubscriber>();
        var sources = new[] { new EventSource("orders", ["order-placed"]) };
        Assert.Equal(EventSubscribeErrorCode.Invalid, (await subscriber.SubscribeAsync(new EventSubscription("warehouse", "Bad Name", sources))).Error.Code);
        Assert.Equal(EventSubscribeErrorCode.Invalid, (await subscriber.SubscribeAsync(new EventSubscription("warehouse", "reserve", []))).Error.Code);
        Assert.Equal(EventSubscribeErrorCode.Invalid, (await subscriber.SubscribeAsync(new EventSubscription("warehouse", "reserve", sources, MaxAttempts: 0))).Error.Code);

        var subscribed = await subscriber.SubscribeAsync(new EventSubscription("warehouse", "reserve", sources));
        Assert.True(subscribed.IsSuccess);
        var again = await subscriber.SubscribeAsync(new EventSubscription("warehouse", "reserve", sources)); // idempotent: a second instance
        Assert.True(again.IsSuccess);
        Assert.Equal(1, (await bus.PublishAsync(good)).Value.QueuesReached);
        await subscribed.Value.DisposeAsync();
        await again.Value.DisposeAsync();
    }

    // ---- Holds ----

    [Fact]
    public async Task An_aggregate_whose_publish_fails_is_held_with_backoff_while_other_aggregates_go_on_and_then_continues_in_order()
    {
        var probe = new RecordingProbe();
        var blocked = Guid.CreateVersion7();
        var failing = 1;
        await using var host = await EventsHost.StartAsync(new EventsHostOptions
        {
            Probe = probe,
            WrapPublisher = inner => new FailingPublisher(inner, e => e.AggregateId == blocked && Volatile.Read(ref failing) == 1
                ? new EventPublishError(EventPublishErrorCode.Unavailable, "the broker is busy")
                : null),
        });
        await EventuallyAsync(() => OutboxKillTests.RoutableAsync(host), "the handler subscribed"); // so the only holds are the injected ones
        var free = Guid.CreateVersion7();
        await host.PlaceOrderAsync(blocked, "BLOCKED-1", 1);
        await host.PlaceOrderAsync(free, "FREE-1", 1);
        await host.PlaceOrderAsync(blocked, "BLOCKED-2", 1, newOrder: false);
        await host.PlaceOrderAsync(free, "FREE-2", 1, newOrder: false);

        await EventuallyAsync(() => probe.Handled.Count == 2 && probe.Held.Count >= 2, "the free aggregate handled while the other is held twice");
        Assert.All(await host.ReceiptsAsync(), r => Assert.Equal(free, r.OrderId));
        Assert.Contains(blocked, host.Dispatcher().Held);
        var holds = probe.Held.Take(2).ToList();
        Assert.All(holds, h => Assert.Equal((blocked, EventPublishErrorCode.Unavailable), (h.AggregateId, h.Code)));
        Assert.Equal([TimeSpan.FromMilliseconds(100), TimeSpan.FromMilliseconds(200)], holds.Select(h => h.Backoff)); // doubling
        Assert.DoesNotContain(probe.Publishing, e => e.AggregateId == blocked && e.AggregateSequence == 2); // the later event waits behind the first
        Assert.Equal(2, await host.ProducerAsync(db => db.Set<OutboxMessage>().CountAsync(m => m.AggregateId == blocked)));

        Volatile.Write(ref failing, 0);
        await EventuallyAsync(() => probe.Handled.Count == 4, "the held aggregate handled after it is released");
        Assert.Equal(["BLOCKED-1", "BLOCKED-2"], (await host.ReceiptsAsync()).Where(r => r.OrderId == blocked).Select(r => r.Sku));
        Assert.Empty(host.Dispatcher().Held);
    }

    [Fact]
    public async Task An_event_no_handler_is_bound_to_yet_stays_in_the_outbox_held_as_no_route_and_is_delivered_once_a_handler_subscribes()
    {
        var probe = new RecordingProbe();
        var host = await EventsHost.StartAsync(new EventsHostOptions { Consumer = false, Probe = probe });
        var order = Guid.CreateVersion7();
        await host.PlaceOrderAsync(order, "SKU-1", 2);
        await EventuallyAsync(() => probe.Held.Count >= 2, "the aggregate held twice");
        Assert.All(probe.Held, h => Assert.Equal((order, EventPublishErrorCode.NoRoute), (h.AggregateId, h.Code)));
        Assert.Equal(1, await host.OutboxCountAsync());
        await host.StopAsync();

        try
        {
            await using var restarted = await EventsHost.StartAsync(new EventsHostOptions { Reuse = host });
            await EventuallyAsync(async () => (await restarted.ReceiptsAsync()).Count == 1 && await restarted.OutboxCountAsync() == 0, "delivered once the handler subscribed");
            Assert.Equal(order, Assert.Single(await restarted.ReceiptsAsync()).OrderId);
        }
        finally
        {
            await host.DisposeAsync();
        }
    }

    // ---- Crash windows ----

    [Fact]
    public async Task A_crash_after_the_broker_has_the_event_and_before_its_row_is_deleted_publishes_it_again_and_the_inbox_skips_it()
    {
        var crashes = 1;
        var probe = new RecordingProbe();
        probe.AfterPublish = _ =>
        {
            if (Interlocked.Exchange(ref crashes, 0) == 1)
                throw new IOException("simulated crash after the publish, before the delete");
        };
        await using var host = await EventsHost.StartAsync(new EventsHostOptions { Probe = probe });
        var order = Guid.CreateVersion7();
        var messageId = await host.PlaceOrderAsync(order, "SKU-1", 4);

        await EventuallyAsync(() => probe.Handled.Count == 1 && probe.Duplicates.Count == 1, "one copy handled and the other skipped");
        Assert.Equal(2, probe.Published.Count(e => e.MessageId == messageId)); // published twice with the same message id
        Assert.Equal(messageId, probe.Duplicates.Single().MessageId);
        Assert.Single(await host.ReceiptsAsync());
        Assert.Equal(4, (await host.ConsumerAsync(db => db.Stock.SingleAsync())).Reserved);
        await EventuallyAsync(async () => await host.OutboxCountAsync() == 0, "the row deleted on the second pass");
    }

    [Fact]
    public async Task A_crash_after_the_handlers_commit_and_before_its_ack_redelivers_the_event_after_the_restart_and_the_inbox_skips_it()
    {
        var probe = new RecordingProbe();
        AckDroppingSubscriber? dropping = null;
        var host = await EventsHost.StartAsync(new EventsHostOptions
        {
            Probe = probe,
            WrapSubscriber = inner => dropping = new AckDroppingSubscriber(inner, _ => true),
        });
        var order = Guid.CreateVersion7();
        var messageId = await host.PlaceOrderAsync(order, "SKU-1", 6);
        await EventuallyAsync(() => dropping!.Dropped.Count == 1, "the handler committed and its ack was lost");
        Assert.Equal(1, await host.InboxCountAsync());
        await host.StopAsync(); // the member leaves with the delivery unacked

        var restartedProbe = new RecordingProbe();
        try
        {
            await using var restarted = await EventsHost.StartAsync(new EventsHostOptions { Reuse = host, Probe = restartedProbe });
            await EventuallyAsync(() => restartedProbe.Duplicates.Count == 1, "the redelivered event skipped by the inbox");
            Assert.Equal(messageId, restartedProbe.Duplicates.Single().MessageId);
            Assert.Empty(restartedProbe.Handled);
            Assert.Single(await restarted.ReceiptsAsync());
            Assert.Equal(6, (await restarted.ConsumerAsync(db => db.Stock.SingleAsync())).Reserved);
        }
        finally
        {
            await host.DisposeAsync();
        }
    }

    [Fact]
    public async Task A_handler_that_fails_rolls_back_everything_it_wrote_and_is_retried_until_it_succeeds()
    {
        var probe = new RecordingProbe();
        var failures = 2;
        var behaviour = new TestHandlerBehaviour { FailWith = (_, _) => Interlocked.Decrement(ref failures) >= 0 ? new InvalidOperationException("not yet") : null };
        await using var host = await EventsHost.StartAsync(new EventsHostOptions { Probe = probe, Behaviour = behaviour });
        await host.PlaceOrderAsync(Guid.CreateVersion7(), "SKU-1", 3);

        await EventuallyAsync(() => probe.Handled.Count == 1, "handled on the third attempt");
        Assert.Equal([1, 2], probe.Failures.Select(f => f.Delivery.Attempt));
        Assert.Equal(3, probe.Handled.Single().Attempt);
        Assert.Single(await host.ReceiptsAsync());
        Assert.Equal(3, (await host.ConsumerAsync(db => db.Stock.SingleAsync())).Reserved);
    }

    [Fact]
    public async Task A_payload_that_cannot_be_decoded_is_dead_lettered_at_once_without_retries()
    {
        var probe = new RecordingProbe();
        await using var host = await EventsHost.StartAsync(new EventsHostOptions { Probe = probe, Dispatcher = false });
        await EventuallyAsync(() => OutboxKillTests.RoutableAsync(host), "the handler subscribed");
        var forged = new OutgoingEvent(ProducerModule, Guid.CreateVersion7(), TestOrderPlaced.WireName, Guid.CreateVersion7(), 1, DateTimeOffset.UtcNow, Guid.CreateVersion7(), [0xFF, 0x00, 0x01]);
        Assert.True((await host.Get<IEventPublisher>().PublishAsync(forged)).IsSuccess);

        await EventuallyAsync(async () => probe.Failures.Count == 1 && (await OutboxDoneWhenTests.DeadLettersAsync(host)).Count == 1, "the nack reported and the letter in the dead-letter queue");
        var failure = Assert.Single(probe.Failures);
        Assert.False(failure.Retryable);
        Assert.Equal(1, failure.Delivery.Attempt);
        var letter = Assert.Single(await OutboxDoneWhenTests.DeadLettersAsync(host));
        Assert.Equal((Crossdock.Messaging.Groups.FailureKind.Nack, 1), (letter.Reason, letter.Attempts));
        Assert.StartsWith("undecodable: ", letter.Detail, StringComparison.Ordinal);
        Assert.Empty(await host.ReceiptsAsync());
        Assert.Equal(0, await host.InboxCountAsync());
    }

    [Fact]
    public async Task A_record_without_event_headers_on_a_handlers_queue_is_dead_lettered_at_once_as_not_an_event()
    {
        var probe = new RecordingProbe();
        await using var host = await EventsHost.StartAsync(new EventsHostOptions { Probe = probe, Dispatcher = false });
        await EventuallyAsync(() => OutboxKillTests.RoutableAsync(host), "the handler subscribed");
        var routed = await host.ExchangeAsync(c => c.HandleAsync(new Crossdock.Messaging.Exchanges.PublishToExchange(
            Crossdock.Messaging.Events.EventBus.ExchangeOf(ProducerModule), TestOrderPlaced.WireName, new Crossdock.Messaging.Storage.AppendRecord(null, [1, 2, 3], null, null))));
        Assert.True(routed.IsSuccess);

        await EventuallyAsync(async () => (await OutboxDoneWhenTests.DeadLettersAsync(host)).Count == 1, "the letter in the dead-letter queue");
        var letter = Assert.Single(await OutboxDoneWhenTests.DeadLettersAsync(host));
        Assert.Equal((Crossdock.Messaging.Groups.FailureKind.Nack, 1), (letter.Reason, letter.Attempts));
        Assert.StartsWith("not an event", letter.Detail, StringComparison.Ordinal);
        Assert.Empty(probe.Failures); // the handler never saw it
    }

    // ---- Pruning ----

    [Fact]
    public async Task Pruning_deletes_only_the_inbox_rows_below_the_queues_retained_log_start_and_a_rewind_after_it_runs_no_effect_twice()
    {
        var probe = new RecordingProbe();
        await using var host = await EventsHost.StartAsync(new EventsHostOptions
        {
            Probe = probe,
            Settings = new Dictionary<string, string?> { ["consumer:Inbox:PruneGrace"] = "00:00:00.001" }, // a 1 ms grace: positions alone decide (InboxPruneGraceTests covers the grace)
        });
        for (var i = 0; i < 3; i++)
        {
            await host.PlaceOrderAsync(Guid.CreateVersion7(), $"SKU-{i}", 1);
            await EventuallyAsync(() => probe.Handled.Count == i + 1, $"order {i} handled and acked"); // one at a time: offsets 0, 1, 2
        }

        // All three are acked, but a rewind can still reach them while the queue log keeps them: nothing is pruned.
        var runner = host.ReserveRunner();
        Assert.Equal(0, await runner.PruneAsync());
        Assert.Equal(3, await host.InboxCountAsync());

        // Retention deletes the segment that holds offsets 0 to 2; offset 3 is in the active segment.
        var log = QueueLog(host);
        log.Roll();
        await host.PlaceOrderAsync(Guid.CreateVersion7(), "SKU-3", 1);
        await EventuallyAsync(() => probe.Handled.Count == 4, "order 3 handled");
        log.Reconfigure(log.Config with { RetentionBytes = 1 });
        Assert.Equal(1, log.ApplyRetention());
        Assert.Equal(3, log.LogStartOffset);

        Assert.Equal(3, await runner.PruneAsync());
        var message = Assert.Single(await host.ConsumerAsync(db => db.Set<InboxMessage>().ToListAsync()));
        var left = Assert.Single(await host.ConsumerAsync(db => db.Set<InboxMessagePosition>().ToListAsync()));
        Assert.Equal((message.MessageId, 3L), (left.MessageId, left.QueueOffset));
        Assert.Equal(3, probe.PrunedRows);
        Assert.Equal(3, await host.ChangesAsync<TestConsumerDbContext>(TestConsumerDbContext.Prefix + "inbox_messages", "D"));
        Assert.Equal(3, await host.ChangesAsync<TestConsumerDbContext>(TestConsumerDbContext.Prefix + "inbox_message_positions", "D"));
        Assert.Equal(0, await runner.PruneAsync());

        // A rewind to the earliest offset the queue still has delivers offset 3 again: its inbox row is still there, so the
        // handler does not run again.
        await using (var scope = host.Scope(ExchangeTestKit.Actor))
        {
            var rewound = await scope.Get<Crossdock.Messaging.Groups.Replay.ReplayCommands>().HandleAsync(new Crossdock.Messaging.Groups.Replay.RewindGroup(
                ReserveQueue, new Crossdock.Messaging.Groups.SubscriptionTarget.Queue(ReserveQueue), new Crossdock.Messaging.Groups.Replay.RewindTo.Earliest()));
            Assert.True(rewound.IsSuccess, rewound.IsFailure ? rewound.Error.Message : null);
        }

        await EventuallyAsync(() => probe.Duplicates.Count == 1, "the rewound event skipped by the inbox");
        Assert.Equal(left.MessageId, probe.Duplicates.Single().MessageId);
        Assert.Equal(4, probe.Handled.Count);
        Assert.Equal(4, (await host.ReceiptsAsync()).Count);
        Assert.Equal(4, await host.ConsumerAsync(db => db.Stock.SumAsync(s => s.Reserved)));
    }

    /// <summary>The reserve-stock handler's queue log (one partition until it is split).</summary>
    internal static Crossdock.Messaging.Storage.PartitionLog QueueLog(MessagingTestHost host)
    {
        var topic = host.Get<Crossdock.Messaging.Exchanges.ExchangeBroker>().FindQueue(ReserveQueue)!.Topic;
        return topic.Handle(Assert.Single(topic.Layout.Partitions).Id)!.Log!;
    }

    // ---- The writer ----

    [Fact]
    public async Task The_writer_numbers_each_aggregates_events_from_one_and_stamps_the_scopes_correlation_id()
    {
        await using var host = await EventsHost.StartAsync(new EventsHostOptions { Dispatcher = false, Consumer = false });
        var a = Guid.CreateVersion7();
        var b = Guid.CreateVersion7();
        var correlation = Guid.NewGuid();
        await using (var scope = host.Scope())
        {
            scope.Get<ActorContext>().Set(Clerk, correlation.ToString("D"));
            var writer = scope.Get<OutboxWriter<TestProducerDbContext>>();
            await writer.AddAsync(new TestOrderPlaced(a, "A1", 1));
            await writer.AddAsync(new TestOrderPlaced(b, "B1", 1));
            await writer.AddAsync(new TestOrderPlaced(a, "A2", 1));
            await scope.Get<TestProducerDbContext>().SaveChangesAsync();
        }

        var rows = await host.ProducerAsync(db => db.Set<OutboxMessage>().ToListAsync());
        Assert.Equal(
            new[] { (a, 1L, "A1"), (a, 2L, "A2"), (b, 1L, "B1") }.OrderBy(r => r.Item1).ThenBy(r => r.Item2),
            (await Task.WhenAll(rows.Select(async r => (r.AggregateId, r.AggregateSequence, await SkuOfAsync(host, r.Id))))).OrderBy(r => r.AggregateId).ThenBy(r => r.AggregateSequence));
        Assert.All(rows, r => Assert.Equal((correlation, TestOrderPlaced.WireName, 1), (r.CorrelationId, r.EventName, r.EventVersion)));
        Assert.All(rows, r => Assert.Equal(7, r.Id.Version));
        var sequences = await host.ProducerAsync(db => db.Set<OutboxAggregateSequence>().OrderBy(s => s.LastSequence).ToListAsync());
        Assert.Equal([(b, "test-order", 1L), (a, "test-order", 2L)], sequences.Select(s => (s.AggregateId, s.AggregateType, s.LastSequence)));
    }

    [Fact]
    public async Task The_writer_refuses_an_event_its_context_does_not_map_an_empty_aggregate_id_a_non_guid_correlation_id_and_a_type_clash()
    {
        await using var host = await EventsHost.StartAsync(new EventsHostOptions { Dispatcher = false, Consumer = false, ShipmentHandler = false });
        await using var scope = host.Scope();
        scope.Get<ActorContext>().Set(Clerk, "not-a-guid");
        var writer = scope.Get<OutboxWriter<TestProducerDbContext>>();
        Assert.Contains("is not a GUID", (await Assert.ThrowsAsync<InvalidOperationException>(() => writer.AddAsync(new TestOrderPlaced(Guid.CreateVersion7(), "X", 1)))).Message);

        await using var ok = host.Scope(Clerk);
        var okWriter = ok.Get<OutboxWriter<TestProducerDbContext>>();
        await Assert.ThrowsAsync<ArgumentException>(() => okWriter.AddAsync(new TestOrderPlaced(Guid.Empty, "X", 1)));
        Assert.Contains("does not map event", (await Assert.ThrowsAsync<InvalidOperationException>(() => okWriter.AddAsync(new UnmappedEvent(Guid.CreateVersion7())))).Message);

        var shared = Guid.CreateVersion7();
        await okWriter.AddAsync(new TestOrderPlaced(shared, "X", 1));
        var clash = await Assert.ThrowsAsync<InvalidOperationException>(() => okWriter.AddAsync(Shipment(shared)));
        Assert.Contains("is a 'test-order', not a 'test-shipment'", clash.Message);
    }

    // ---- The change log ----

    [Fact]
    public async Task Every_outbox_and_inbox_row_is_change_logged_with_who_wrote_and_deleted_it()
    {
        var probe = new RecordingProbe();
        await using var host = await EventsHost.StartAsync(new EventsHostOptions { Probe = probe });
        var correlation = Guid.NewGuid();
        var order = Guid.CreateVersion7();
        await using (var scope = host.Scope())
        {
            scope.Get<ActorContext>().Set(Clerk, correlation.ToString("D"));
            var db = scope.Get<TestProducerDbContext>();
            db.Orders.Add(new TestOrder { Id = order, Sku = "SKU-1", Quantity = 1 });
            await scope.Get<OutboxWriter<TestProducerDbContext>>().AddAsync(new TestOrderPlaced(order, "SKU-1", 1));
            await db.SaveChangesAsync();
        }

        await EventuallyAsync(async () => probe.Handled.Count == 1 && await host.OutboxCountAsync() == 0, "handled and deleted");
        var produced = await host.ChangeRowsAsync<TestProducerDbContext>();
        var c = correlation.ToString("D");
        Assert.Contains(("tprod_outbox_messages", "I", Clerk, c), produced);
        Assert.Contains(("tprod_outbox_aggregate_sequences", "I", Clerk, c), produced);
        Assert.Contains(("tprod_outbox_event_test_order_placed_v1", "I", Clerk, c), produced);
        Assert.Contains(produced, r => (r.Table, r.Operation, r.Actor) == ("tprod_outbox_messages", "D", "system:outbox:producer"));
        Assert.Contains(produced, r => (r.Table, r.Operation, r.Actor) == ("tprod_outbox_event_test_order_placed_v1", "D", "system:outbox:producer"));

        const string handler = "system:event-handler:consumer.reserve-stock";
        var consumed = await host.ChangeRowsAsync<TestConsumerDbContext>();
        Assert.Contains(("tcons_inbox_messages", "I", handler, c), consumed);
        Assert.Contains(("tcons_inbox_message_positions", "I", handler, c), consumed);
        Assert.Contains(("tcons_receipts", "I", handler, c), consumed);
        Assert.Contains(consumed, r => (r.Table, r.Operation, r.Actor) == ("tcons_inbox_handlers", "I", handler));
    }

    private static Task<string> SkuOfAsync(MessagingTestHost host, Guid messageId) =>
        host.ProducerAsync(db => db.Set<Dictionary<string, object>>(TestProducerDbContext.Prefix + EventLayout.TableName(TestOrderPlaced.WireName, TestOrderPlaced.WireVersion))
            .Where(r => EF.Property<Guid>(r, EventLayout.MessageIdColumn) == messageId)
            .Select(r => EF.Property<string>(r, "Sku"))
            .SingleAsync());

    internal static TestShipmentPlanned Shipment(Guid id) => new(
        id, new TestAddress("1 Dock Road", "Leeds"), null, null, null, [new TestLine("SKU-1", 2, null)], [], 1.5m, new DateTimeOffset(2026, 12, 7, 9, 0, 0, TimeSpan.Zero), TestShipMode.Ground);

    public sealed record UnmappedEvent([property: Crossdock.Wire.WireField(1)] Guid AggregateId) : IEvent
    {
        public static string WireName => "test.unmapped";

        public static ushort WireVersion => 1;

        public static string AggregateType => "test-unmapped";
    }
}
