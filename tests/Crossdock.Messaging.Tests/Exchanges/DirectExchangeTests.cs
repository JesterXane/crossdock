using Crossdock.Messaging.Exchanges;
using static Crossdock.Messaging.Tests.ExchangeTestKit;

namespace Crossdock.Messaging.Tests.Exchanges;

/// <summary>Done-when, direct exchange: a message goes to the queues bound with exactly its routing key.</summary>
public sealed class DirectExchangeTests
{
    [Fact]
    public async Task Each_queue_gets_the_messages_whose_routing_key_equals_its_binding_key()
    {
        await using var host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { BackgroundServices = false });
        await host.DeclareExchangeAsync("edi", ExchangeType.Direct);
        foreach (var queue in new[] { "po-850", "asn-856", "all-docs" })
            await host.DeclareQueueAsync(queue);
        await host.BindQueueAsync("edi", "po-850", Key("edi.850"));
        await host.BindQueueAsync("edi", "asn-856", Key("edi.856"));
        await host.BindQueueAsync("edi", "all-docs", Key("edi.850"));
        await host.BindQueueAsync("edi", "all-docs", Key("edi.856"));

        var first = await host.PublishOkAsync("edi", "edi.850", "PO 1");
        await host.PublishOkAsync("edi", "edi.856", "ASN 1");
        await host.PublishOkAsync("edi", "edi.850", "PO 2");

        Assert.Equal(["all-docs", "po-850"], first.Queues.Select(q => q.Queue).Order());
        Assert.Equal(["PO 1", "PO 2"], await host.ValuesAsync("po-850"));
        Assert.Equal(["ASN 1"], await host.ValuesAsync("asn-856"));
        Assert.Equal(["PO 1", "ASN 1", "PO 2"], await host.ValuesAsync("all-docs"));
    }

    [Theory]
    [InlineData("edi.850 ")]
    [InlineData("EDI.850")]
    [InlineData("edi")]
    [InlineData("edi.850.x")]
    [InlineData("")]
    public async Task Only_an_exact_routing_key_matches(string routingKey)
    {
        await using var host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { BackgroundServices = false });
        await host.DeclareExchangeAsync("edi", ExchangeType.Direct);
        await host.DeclareQueueAsync("po-850");
        await host.BindQueueAsync("edi", "po-850", Key("edi.850"));

        var result = await host.PublishAsync("edi", routingKey, "PO");

        Assert.True(result.IsFailure);
        Assert.Equal(ExchangeErrorCode.Unroutable, result.Error.Code);
        Assert.Empty(await host.ValuesAsync("po-850"));
    }
}
