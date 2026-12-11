using Crossdock.Wire.Events;
using Crossdock.Wire.Requests;
using Crossdock.Eventing.Outbox;
using Crossdock.Messaging.Groups;
using Crossdock.Messaging.Groups.DeadLetters;
using Crossdock.Messaging.Tests.Groups;
using Microsoft.EntityFrameworkCore;
using static Crossdock.Messaging.Tests.Events.EventsHost;

namespace Crossdock.Messaging.Tests.Events;

/// <summary>
/// The "Done when" of MSG 9: an event committed but not yet dispatched survives a stop and is delivered on restart; the same
/// event delivered twice has its effect once; a handler that fails 5 times leaves the event in its dead-letter queue; a
/// rolled-back transaction publishes nothing. (The hard-kill variant of the first is in <see cref="OutboxKillTests"/>.)
/// </summary>
public sealed class OutboxDoneWhenTests
{
    [Fact]
    public async Task An_event_committed_but_not_dispatched_when_the_host_stops_is_delivered_once_after_the_restart()
    {
        // The dispatcher reaches the event and is stopped before it can publish it.
        var reached = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        var probe = new RecordingProbe
        {
            BeforePublish = async (_, ct) =>
            {
                reached.TrySetResult();
                await Task.Delay(Timeout.Infinite, ct);
            },
        };
        var host = await EventsHost.StartAsync(new EventsHostOptions { Probe = probe });
        var order = Guid.CreateVersion7();
        var messageId = await host.PlaceOrderAsync(order, "SKU-1", 3);
        await reached.Task.WaitAsync(TimeSpan.FromSeconds(30));
        await host.StopAsync();

        Assert.Empty(probe.Published);
        Assert.Equal(1, await ProducerFileAsync(host.ContentRoot, db => db.Set<OutboxMessage>().CountAsync(m => m.Id == messageId))); // still in the outbox
        Assert.Equal(0, await ConsumerFileAsync(host.ContentRoot, db => db.Set<Crossdock.Eventing.Inbox.InboxMessage>().CountAsync()));
        var restartedProbe = new RecordingProbe();
        try
        {
            await using var restarted = await EventsHost.StartAsync(new EventsHostOptions { Reuse = host, Probe = restartedProbe });
            await EventuallyAsync(async () => restartedProbe.Handled.Count == 1 && await restarted.OutboxCountAsync() == 0, "the event handled, acked and its row deleted");

            var receipt = Assert.Single(await restarted.ReceiptsAsync());
            Assert.Equal((order, 1L, "SKU-1"), (receipt.OrderId, receipt.Sequence, receipt.Sku));
            Assert.Equal(3, (await restarted.ConsumerAsync(db => db.Stock.SingleAsync())).Reserved);
            Assert.Equal(messageId, Assert.Single(restartedProbe.Handled).MessageId);
        }
        finally
        {
            await host.DisposeAsync();
        }
    }

    [Fact]
    public async Task An_event_written_while_no_dispatcher_runs_waits_in_the_outbox_and_is_delivered_when_one_starts()
    {
        var host = await EventsHost.StartAsync(new EventsHostOptions { Dispatcher = false });
        var order = Guid.CreateVersion7();
        await host.PlaceOrderAsync(order, "SKU-2", 1);
        await Task.Delay(300); // the consumer is subscribed and idle: nothing can arrive without a dispatcher
        Assert.Empty(await host.ReceiptsAsync());
        Assert.Equal(1, await host.OutboxCountAsync());
        await host.StopAsync();

        try
        {
            await using var restarted = await EventsHost.StartAsync(new EventsHostOptions { Reuse = host });
            await EventuallyAsync(async () => (await restarted.ReceiptsAsync()).Count == 1 && await restarted.OutboxCountAsync() == 0, "delivered after the restart");
            Assert.Equal(order, Assert.Single(await restarted.ReceiptsAsync()).OrderId);
        }
        finally
        {
            await host.DisposeAsync();
        }
    }

    [Fact]
    public async Task The_same_event_delivered_twice_has_its_effect_once()
    {
        var probe = new RecordingProbe();
        await using var host = await EventsHost.StartAsync(new EventsHostOptions { Probe = probe });
        var order = Guid.CreateVersion7();
        await host.PlaceOrderAsync(order, "SKU-3", 5);
        await EventuallyAsync(() => probe.Handled.Count == 1, "the first delivery handled");

        // The broker gets the very same event again (as after a crash between its ack and the outbox delete).
        var again = await host.Get<IEventPublisher>().PublishAsync(Assert.Single(probe.Published));
        Assert.True(again.IsSuccess);
        await EventuallyAsync(() => probe.Duplicates.Count == 1, "the second delivery skipped by the inbox");

        Assert.Equal(probe.Handled.Single().MessageId, probe.Duplicates.Single().MessageId);
        Assert.Single(await host.ReceiptsAsync());
        Assert.Equal(5, (await host.ConsumerAsync(db => db.Stock.SingleAsync())).Reserved);
        Assert.Equal(1, await host.InboxCountAsync());
    }

    [Fact]
    public async Task An_event_whose_handler_fails_five_times_is_in_the_handlers_dead_letter_queue_and_other_orders_go_on()
    {
        var probe = new RecordingProbe();
        var behaviour = new TestHandlerBehaviour { FailWith = (e, c) => e.Sku == "POISON" ? new InvalidOperationException($"cannot reserve {e.Sku} (attempt {c.Attempt})") : null };
        await using var host = await EventsHost.StartAsync(new EventsHostOptions { Probe = probe, Behaviour = behaviour });
        var poison = Guid.CreateVersion7();
        var healthy = Guid.CreateVersion7();
        await host.PlaceOrderAsync(poison, "POISON", 1);
        await host.PlaceOrderAsync(healthy, "SKU-4", 2);

        await EventuallyAsync(() => probe.Failures.Count == 5, "five failed attempts");
        await EventuallyAsync(async () => (await DeadLettersAsync(host)).Count == 1, "the letter in the dead-letter queue");

        var letter = Assert.Single(await DeadLettersAsync(host));
        Assert.Equal((FailureKind.Nack, 5), (letter.Reason, letter.Attempts));
        Assert.Contains("cannot reserve POISON (attempt 5)", letter.Detail, StringComparison.Ordinal);
        Assert.Equal([1, 2, 3, 4, 5], probe.Failures.Select(f => f.Delivery.Attempt));
        Assert.All(probe.Failures, f => Assert.True(f.Retryable));

        await EventuallyAsync(async () => (await host.ReceiptsAsync()).Count == 1, "the healthy order handled");
        Assert.Equal(healthy, Assert.Single(await host.ReceiptsAsync()).OrderId);
        Assert.Null(await host.ConsumerAsync(db => db.Stock.SingleOrDefaultAsync(s => s.Sku == "POISON")));
        Assert.Equal(1, await host.InboxCountAsync()); // only the healthy one
    }

    [Fact]
    public async Task A_rolled_back_transaction_publishes_nothing()
    {
        var probe = new RecordingProbe();
        await using var host = await EventsHost.StartAsync(new EventsHostOptions { Probe = probe });
        await using (var scope = host.Scope(Clerk))
        {
            var db = scope.Get<TestProducerDbContext>();
            await using var transaction = await db.Database.BeginTransactionAsync();
            var order = Guid.CreateVersion7();
            db.Orders.Add(new TestOrder { Id = order, Sku = "SKU-5", Quantity = 1 });
            await scope.Get<OutboxWriter<TestProducerDbContext>>().AddAsync(new TestOrderPlaced(order, "SKU-5", 1));
            await db.SaveChangesAsync();
            await transaction.RollbackAsync();
        }

        Assert.Equal(0, await host.Dispatcher().DispatchOnceAsync());
        Assert.Equal(0, await host.OutboxCountAsync());
        Assert.Equal(0, await host.ProducerAsync(db => db.Orders.CountAsync()));
        Assert.Equal(0, await host.ProducerAsync(db => db.Set<OutboxAggregateSequence>().CountAsync()));

        // A later committed event is published, so the dispatcher was running all along.
        await host.PlaceOrderAsync(Guid.CreateVersion7(), "SKU-6", 1);
        await EventuallyAsync(async () => (await host.ReceiptsAsync()).Count == 1, "the committed order handled");
        Assert.DoesNotContain(probe.Publishing, e => e.AggregateId != probe.Published.Single().AggregateId);
        Assert.Equal("SKU-6", Assert.Single(await host.ReceiptsAsync()).Sku);
    }

    internal static async Task<IReadOnlyList<DeadLetter>> DeadLettersAsync(MessagingTestHost host)
    {
        await using var scope = host.Scope(ExchangeTestKit.Actor);
        var listed = await scope.Get<DeadLetterCommands>().HandleAsync(new ListDeadLetters(ReserveQueue, DeadLetterTarget.Queue(ReserveQueue)));
        return listed.IsSuccess ? listed.Value : [];
    }
}
