using Crossdock.Messaging.Exchanges;
using Crossdock.Messaging.Exchanges.Routing;
using static Crossdock.Messaging.Tests.ExchangeTestKit;

namespace Crossdock.Messaging.Tests.Exchanges;

/// <summary>
/// Done-when, headers exchange: all, any, all-with-x and any-with-x (RabbitMQ 3.10+). The plain modes ignore x- arguments;
/// the -with-x modes include them.
/// </summary>
public sealed class HeadersExchangeTests
{
    [Fact]
    public async Task Each_match_mode_sends_the_right_messages_to_its_queue()
    {
        await using var host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { BackgroundServices = false });
        await host.DeclareExchangeAsync("docs", ExchangeType.Headers);
        var bindings = new (string Queue, BindingRule Rule)[]
        {
            ("all", Headers(HeaderMatchMode.All, ("format", "edi"), ("type", "850"))),
            ("any", Headers(HeaderMatchMode.Any, ("format", "edi"), ("type", "856"))),
            ("all-with-x", Headers(HeaderMatchMode.AllWithX, ("x-partner", "acme"), ("format", "edi"))),
            ("any-with-x", Headers(HeaderMatchMode.AnyWithX, ("x-partner", "acme"))),
            ("all-ignores-x", Headers(HeaderMatchMode.All, ("x-partner", "acme"), ("format", "edi"))),
            ("any-only-x", Headers(HeaderMatchMode.Any, ("x-partner", "acme"))),
        };
        foreach (var (queue, rule) in bindings)
        {
            await host.DeclareQueueAsync(queue);
            await host.BindQueueAsync("docs", queue, rule);
        }

        var m1 = await host.PublishOkAsync("docs", "", "m1", null, ("format", "edi"), ("type", "850"));
        var m2 = await host.PublishOkAsync("docs", "", "m2", null, ("format", "edi"), ("x-partner", "acme"));
        var m3 = await host.PublishOkAsync("docs", "", "m3", null, ("x-partner", "acme"));
        var none = await host.PublishAsync("docs", "", "m4", null, ("format", "csv"), ("type", "999"));

        Assert.Equal(["all", "all-ignores-x", "any"], m1.Queues.Select(q => q.Queue).Order());
        Assert.Equal(["all-ignores-x", "all-with-x", "any", "any-with-x"], m2.Queues.Select(q => q.Queue).Order());
        Assert.Equal(["any-with-x"], m3.Queues.Select(q => q.Queue));
        Assert.Equal(ExchangeErrorCode.Unroutable, none.Error.Code);

        Assert.Equal(["m1"], await host.ValuesAsync("all"));
        Assert.Equal(["m1", "m2"], await host.ValuesAsync("any"));
        Assert.Equal(["m2"], await host.ValuesAsync("all-with-x"));
        Assert.Equal(["m2", "m3"], await host.ValuesAsync("any-with-x"));
        Assert.Equal(["m1", "m2"], await host.ValuesAsync("all-ignores-x"));
        Assert.Empty(await host.ValuesAsync("any-only-x")); // its only argument is ignored, so nothing matches
    }

    [Fact]
    public void Matching_needs_the_exact_value_and_all_with_no_arguments_matches_everything()
    {
        var headers = new[] { new Storage.RecordHeader("format", "edi"u8.ToArray()), new Storage.RecordHeader("empty", null) };

        Assert.True(HeadersMatcher.Matches((BindingRule.Headers)Headers(HeaderMatchMode.All), headers));
        Assert.False(HeadersMatcher.Matches((BindingRule.Headers)Headers(HeaderMatchMode.Any), headers));
        Assert.False(HeadersMatcher.Matches((BindingRule.Headers)Headers(HeaderMatchMode.All, ("format", "EDI")), headers));
        Assert.False(HeadersMatcher.Matches((BindingRule.Headers)Headers(HeaderMatchMode.All, ("empty", "")), headers));
        Assert.True(HeadersMatcher.Matches((BindingRule.Headers)Headers(HeaderMatchMode.AnyWithX, ("format", "edi"), ("x-a", "b")), headers));
    }
}
