using Crossdock.Messaging.Exchanges;

namespace Crossdock.Messaging.Tests.Exchanges;

/// <summary>The built-in default exchange (the empty name): every queue is bound to it by its own name, and it is not stored.</summary>
public sealed class DefaultExchangeTests
{
    [Fact]
    public async Task A_message_published_to_the_default_exchange_goes_to_the_queue_named_by_its_routing_key()
    {
        await using var host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { BackgroundServices = false });
        await host.DeclareQueueAsync("invoices");
        await host.DeclareQueueAsync("payments");

        var routed = await host.PublishOkAsync(ExchangeNames.DefaultExchange, "invoices", "INV-1");
        await host.PublishOkAsync(ExchangeNames.DefaultExchange, "payments", "PAY-1");
        var missing = await host.PublishAsync(ExchangeNames.DefaultExchange, "no-such-queue", "lost?");

        Assert.Equal("invoices", Assert.Single(routed.Queues).Queue);
        Assert.Equal(["INV-1"], await host.ValuesAsync("invoices"));
        Assert.Equal(["PAY-1"], await host.ValuesAsync("payments"));
        Assert.Equal(ExchangeErrorCode.Unroutable, missing.Error.Code);

        // Stored once too, in the default exchange's log; no exchange row exists for it.
        var log = await host.Get<Broker.MessageBroker>().GetTopicAsync(ExchangeNames.ExchangeTopic(ExchangeNames.DefaultExchange));
        Assert.NotNull(log);
        await using var scope = host.Scope();
        Assert.Empty(scope.Db().Exchanges);
    }

    [Fact]
    public async Task The_default_exchange_cannot_be_declared_deleted_or_bound()
    {
        await using var host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { BackgroundServices = false });
        await host.DeclareQueueAsync("q");

        var declare = await host.ExchangeAsync(c => c.HandleAsync(new DeclareExchange(ExchangeNames.DefaultExchange, ExchangeType.Direct)));
        var delete = await host.ExchangeAsync(c => c.HandleAsync(new DeleteExchange(ExchangeNames.DefaultExchange)));
        var bind = await host.ExchangeAsync(c => c.HandleAsync(new Bind(ExchangeNames.DefaultExchange, new BindingDestination.ToQueue("q"), new BindingRule.RoutingKey("q"))));

        Assert.Equal(ExchangeErrorCode.InvalidName, declare.Error.Code);
        Assert.Equal(ExchangeErrorCode.InvalidName, delete.Error.Code);
        Assert.Equal(ExchangeErrorCode.InvalidName, bind.Error.Code);
    }
}
