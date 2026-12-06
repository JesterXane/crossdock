using Crossdock.Messaging.Exchanges;
using static Crossdock.Messaging.Tests.ExchangeTestKit;

namespace Crossdock.Messaging.Tests.Exchanges;

/// <summary>Done-when: a binding added at runtime takes effect for the next message (and an unbind too).</summary>
public sealed class RuntimeBindingTests
{
    [Fact]
    public async Task A_binding_added_mid_stream_receives_the_next_message()
    {
        await using var host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { BackgroundServices = false });
        await host.DeclareExchangeAsync("orders", ExchangeType.Topic);
        await host.DeclareQueueAsync("existing");
        await host.DeclareQueueAsync("late");
        await host.BindQueueAsync("orders", "existing", Key("orders.#"));

        for (var i = 0; i < 5; i++)
            await host.PublishOkAsync("orders", "orders.eu", $"before {i}");
        await host.BindQueueAsync("orders", "late", Key("orders.eu"));
        var next = await host.PublishOkAsync("orders", "orders.eu", "after 0");

        Assert.Contains(next.Queues, q => q.Queue == "late");
        Assert.Equal(["after 0"], await host.ValuesAsync("late"));
        Assert.Equal(6, (await host.ValuesAsync("existing")).Count);

        var unbind = await host.ExchangeAsync(c => c.HandleAsync(new Unbind("orders", new BindingDestination.ToQueue("late"), Key("orders.eu"))));
        Assert.True(unbind.IsSuccess);
        var afterUnbind = await host.PublishOkAsync("orders", "orders.eu", "after unbind");
        Assert.DoesNotContain(afterUnbind.Queues, q => q.Queue == "late");
        Assert.Equal(["after 0"], await host.ValuesAsync("late"));
    }

    [Fact]
    public async Task A_binding_added_while_producers_publish_reaches_every_message_published_after_it_returns()
    {
        await using var host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { BackgroundServices = false });
        await host.DeclareExchangeAsync("stream", ExchangeType.Fanout);
        await host.DeclareQueueAsync("first");
        await host.DeclareQueueAsync("second");
        await host.BindQueueAsync("stream", "first", new BindingRule.Fanout());

        var bound = new TaskCompletionSource();
        var started = new TaskCompletionSource();
        var afterBind = new List<string>();
        var published = 0;
        var producer = Task.Run(async () =>
        {
            for (var i = 0; afterBind.Count < 50; i++)
            {
                var boundBefore = bound.Task.IsCompleted;
                var value = $"m{i}";
                await host.PublishOkAsync("stream", "", value);
                published++;
                if (i == 20)
                    started.SetResult();
                if (boundBefore)
                    afterBind.Add(value);
            }
        });

        await started.Task; // bind while the producer is mid-stream
        await host.BindQueueAsync("stream", "second", new BindingRule.Fanout());
        bound.SetResult();
        await producer;

        var second = await host.ValuesAsync("second");
        Assert.Equal(published, (await host.ValuesAsync("first")).Count);
        Assert.All(afterBind, v => Assert.Contains(v, second));
    }
}
