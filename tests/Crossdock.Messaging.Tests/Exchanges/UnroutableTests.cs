using Crossdock.Messaging.Exchanges;
using static Crossdock.Messaging.Tests.ExchangeTestKit;

namespace Crossdock.Messaging.Tests.Exchanges;

/// <summary>Done-when: an unroutable message is never silently dropped.</summary>
public sealed class UnroutableTests
{
    [Fact]
    public async Task An_unroutable_message_goes_to_the_alternate_exchange()
    {
        await using var host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { BackgroundServices = false });
        await host.DeclareExchangeAsync("unrouted", ExchangeType.Fanout);
        await host.DeclareQueueAsync("dead-letters");
        await host.BindQueueAsync("unrouted", "dead-letters", new BindingRule.Fanout());
        await host.DeclareExchangeAsync("edi", ExchangeType.Direct, alternate: "unrouted");
        await host.DeclareQueueAsync("po-850");
        await host.BindQueueAsync("edi", "po-850", Key("edi.850"));

        var routed = await host.PublishOkAsync("edi", "edi.850", "PO");
        var alternate = await host.PublishOkAsync("edi", "edi.999", "unknown document");

        Assert.False(routed.ViaAlternate);
        Assert.True(alternate.ViaAlternate);
        Assert.Equal("edi", alternate.Exchange); // stored once, in the log of the exchange it was published to
        Assert.Equal(["dead-letters"], alternate.Queues.Select(q => q.Queue));
        Assert.Equal(["PO"], await host.ValuesAsync("po-850"));
        Assert.Equal(["unknown document"], await host.ValuesAsync("dead-letters"));
        Assert.Equal("edi.999", (await host.ReadQueueAsync("dead-letters"))[0].RoutingKey);
    }

    [Fact]
    public async Task Without_an_alternate_the_publish_returns_Unroutable_and_stores_nothing()
    {
        await using var host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { BackgroundServices = false });
        await host.DeclareExchangeAsync("edi", ExchangeType.Direct);
        await host.DeclareQueueAsync("po-850");
        await host.BindQueueAsync("edi", "po-850", Key("edi.850"));

        var result = await host.PublishAsync("edi", "edi.999", "unknown document");

        Assert.True(result.IsFailure);
        Assert.Equal(ExchangeErrorCode.Unroutable, result.Error.Code);
        Assert.Contains("no alternate exchange", result.Error.Message, StringComparison.Ordinal);
        var log = await host.Get<Broker.MessageBroker>().GetTopicAsync(ExchangeNames.ExchangeTopic("edi"));
        Assert.All(log!.Handles, h => Assert.Equal(0, h.Log!.LogEndOffset));
    }

    [Fact]
    public async Task When_the_alternate_cannot_route_it_either_the_publish_returns_Unroutable()
    {
        await using var host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { BackgroundServices = false });
        await host.DeclareExchangeAsync("picky-alternate", ExchangeType.Direct);
        await host.DeclareQueueAsync("only-known");
        await host.BindQueueAsync("picky-alternate", "only-known", Key("known"));
        await host.DeclareExchangeAsync("edi", ExchangeType.Direct, alternate: "picky-alternate");

        var result = await host.PublishAsync("edi", "edi.999", "unknown document");

        Assert.Equal(ExchangeErrorCode.Unroutable, result.Error.Code);
        Assert.Contains("alternate exchange could not route it either", result.Error.Message, StringComparison.Ordinal);
        Assert.Empty(await host.ValuesAsync("only-known"));
    }

    [Fact]
    public async Task Publishing_to_a_missing_exchange_or_without_a_value_fails_with_a_typed_error()
    {
        await using var host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { BackgroundServices = false });
        await host.DeclareExchangeAsync("edi", ExchangeType.Fanout);

        var missing = await host.PublishAsync("nope", "x", "v");
        var empty = await host.ExchangeAsync(c => c.HandleAsync(new PublishToExchange("edi", "x", new Storage.AppendRecord(null, null))));

        Assert.Equal(ExchangeErrorCode.ExchangeNotFound, missing.Error.Code);
        Assert.Equal(ExchangeErrorCode.Empty, empty.Error.Code);
    }

    [Fact]
    public async Task A_message_too_large_for_the_exchange_log_is_refused_before_anything_is_stored()
    {
        await using var host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { BackgroundServices = false });
        await host.DeclareExchangeAsync("small", ExchangeType.Fanout, config: TestConfigs.Small(segmentBytes: 2048, indexIntervalBytes: 512));
        await host.DeclareQueueAsync("q");
        await host.BindQueueAsync("small", "q", new BindingRule.Fanout());

        var result = await host.PublishAsync("small", "", new string('x', 4096));

        Assert.Equal(ExchangeErrorCode.RecordTooLarge, result.Error.Code);
        Assert.Empty(await host.ValuesAsync("q"));
    }
}
