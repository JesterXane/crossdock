using Crossdock.Messaging.Exchanges;

namespace Crossdock.Messaging.Tests.Exchanges;

/// <summary>Done-when, fanout exchange: every bound queue gets every message, whatever its routing key.</summary>
public sealed class FanoutExchangeTests
{
    [Fact]
    public async Task Every_bound_queue_gets_every_message()
    {
        await using var host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { BackgroundServices = false });
        await host.DeclareExchangeAsync("events", ExchangeType.Fanout);
        foreach (var queue in new[] { "billing", "warehouse", "audit" })
        {
            await host.DeclareQueueAsync(queue);
            await host.BindQueueAsync("events", queue, new BindingRule.Fanout());
        }

        await host.DeclareQueueAsync("unbound");
        await host.PublishOkAsync("events", "order.created", "e1");
        await host.PublishOkAsync("events", "", "e2");
        await host.PublishOkAsync("events", "anything.at.all", "e3");

        foreach (var queue in new[] { "billing", "warehouse", "audit" })
            Assert.Equal(["e1", "e2", "e3"], await host.ValuesAsync(queue));
        Assert.Empty(await host.ValuesAsync("unbound"));
    }

    [Fact]
    public async Task A_fanout_exchange_with_no_bindings_routes_nothing()
    {
        await using var host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { BackgroundServices = false });
        await host.DeclareExchangeAsync("events", ExchangeType.Fanout);

        var result = await host.PublishAsync("events", "x", "lost?");

        Assert.Equal(ExchangeErrorCode.Unroutable, result.Error.Code);
    }
}
