using Crossdock.Messaging.Data.Entities;
using Crossdock.Messaging.Exchanges;
using Crossdock.Messaging.Exchanges.StoreOnce;
using static Crossdock.Messaging.Tests.ExchangeTestKit;

namespace Crossdock.Messaging.Tests.Exchanges;

/// <summary>Exchange-to-exchange bindings: routing trees, cycles refused when binding, and routing that never revisits an exchange.</summary>
public sealed class ExchangeToExchangeTests
{
    [Fact]
    public async Task A_routing_tree_delivers_to_the_queues_of_every_matching_branch_and_stores_the_message_once()
    {
        await using var host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { BackgroundServices = false });
        // root (topic) -> regions (direct) -> eu / us queues; root -> audit (fanout) -> audit queue.
        await host.DeclareExchangeAsync("root", ExchangeType.Topic);
        await host.DeclareExchangeAsync("regions", ExchangeType.Direct);
        await host.DeclareExchangeAsync("audit", ExchangeType.Fanout);
        foreach (var queue in new[] { "eu", "us", "audit-log" })
            await host.DeclareQueueAsync(queue);
        await host.BindExchangeAsync("root", "regions", Key("orders.*"));
        await host.BindExchangeAsync("root", "audit", Key("#"));
        await host.BindQueueAsync("regions", "eu", Key("orders.eu"));
        await host.BindQueueAsync("regions", "us", Key("orders.us"));
        await host.BindQueueAsync("audit", "audit-log", new BindingRule.Fanout());

        var eu = await host.PublishOkAsync("root", "orders.eu", "order EU");
        var us = await host.PublishOkAsync("root", "orders.us", "order US");
        var other = await host.PublishOkAsync("root", "invoices.eu", "invoice");

        Assert.Equal(["audit-log", "eu"], eu.Queues.Select(q => q.Queue).Order());
        Assert.Equal(["audit-log", "us"], us.Queues.Select(q => q.Queue).Order());
        Assert.Equal(["audit-log"], other.Queues.Select(q => q.Queue));
        Assert.Equal(["order EU"], await host.ValuesAsync("eu"));
        Assert.Equal(["order US"], await host.ValuesAsync("us"));
        Assert.Equal(["order EU", "order US", "invoice"], await host.ValuesAsync("audit-log"));

        // Stored once, in the log of the exchange it was published to; the queues hold pointers into it.
        Assert.Equal("root", eu.Exchange);
        var messages = await host.ReadQueueAsync("eu");
        Assert.Equal(new ExchangePosition(eu.ExchangePartitionId, eu.ExchangeOffset), messages[0].Source);
    }

    [Fact]
    public async Task A_binding_that_would_make_a_cycle_is_refused()
    {
        await using var host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { BackgroundServices = false });
        foreach (var name in new[] { "a", "b", "c" })
            await host.DeclareExchangeAsync(name, ExchangeType.Fanout);
        await host.BindExchangeAsync("a", "b", new BindingRule.Fanout());
        await host.BindExchangeAsync("b", "c", new BindingRule.Fanout());

        var closing = await host.ExchangeAsync(c => c.HandleAsync(new Bind("c", new BindingDestination.ToExchange("a"), new BindingRule.Fanout())));
        var self = await host.ExchangeAsync(c => c.HandleAsync(new Bind("b", new BindingDestination.ToExchange("b"), new BindingRule.Fanout())));
        var fine = await host.ExchangeAsync(c => c.HandleAsync(new Bind("a", new BindingDestination.ToExchange("c"), new BindingRule.Fanout())));

        Assert.Equal(ExchangeErrorCode.Cycle, closing.Error.Code);
        Assert.Equal(ExchangeErrorCode.Cycle, self.Error.Code);
        Assert.True(fine.IsSuccess); // a diamond (a->b->c and a->c) is not a cycle
        await using var scope = host.Scope();
        Assert.Equal(3, scope.Db().Bindings.Count());
    }

    [Fact]
    public async Task Routing_visits_each_exchange_once_even_if_the_tables_hold_a_cycle()
    {
        await using var host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { BackgroundServices = false });
        var a = await host.DeclareExchangeAsync("a", ExchangeType.Fanout);
        var b = await host.DeclareExchangeAsync("b", ExchangeType.Fanout);
        await host.DeclareQueueAsync("qa");
        await host.DeclareQueueAsync("qb");
        await host.BindExchangeAsync("a", "b", new BindingRule.Fanout());
        await host.BindQueueAsync("a", "qa", new BindingRule.Fanout());
        await host.BindQueueAsync("b", "qb", new BindingRule.Fanout());

        // Defensive: write b -> a and b -> b straight into the tables, past the command's cycle check.
        await using (var scope = host.Scope(Actor))
        {
            var db = scope.Db();
            foreach (var destination in new[] { a.Id, b.Id })
            {
                var binding = new Binding { Id = Guid.CreateVersion7(), ExchangeId = b.Id, CreatedAt = DateTime.UtcNow };
                db.Bindings.Add(binding);
                db.BindingExchangeTargets.Add(new BindingExchangeTarget { BindingId = binding.Id, DestinationExchangeId = destination });
            }

            await db.SaveChangesAsync();
        }

        host.Get<ExchangeBroker>().Invalidate();
        var routed = await host.PublishOkAsync("a", "", "once").WaitAsync(TimeSpan.FromSeconds(10));

        Assert.Equal(["qa", "qb"], routed.Queues.Select(q => q.Queue).Order());
        Assert.Equal(["once"], await host.ValuesAsync("qa"));
        Assert.Equal(["once"], await host.ValuesAsync("qb"));
    }
}
