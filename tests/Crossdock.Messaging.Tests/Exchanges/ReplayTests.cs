using System.Globalization;
using Crossdock.Messaging.Exchanges;
using static Crossdock.Messaging.Tests.ExchangeTestKit;

namespace Crossdock.Messaging.Tests.Exchanges;

/// <summary>Done-when: a message routed to a queue can be replayed from the queue's log.</summary>
public sealed class ReplayTests
{
    [Fact]
    public async Task A_one_partition_queue_replays_from_offset_0_in_publish_order_again_and_after_a_restart()
    {
        await using var host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { BackgroundServices = false });
        await host.DeclareExchangeAsync("orders", ExchangeType.Topic);
        await host.DeclareQueueAsync("fifo", partitions: 1);
        await host.BindQueueAsync("orders", "fifo", Key("orders.#"));
        var sent = new List<string>();
        for (var i = 0; i < 300; i++)
        {
            var value = $"order {i.ToString(CultureInfo.InvariantCulture)}";
            await host.PublishOkAsync("orders", i % 2 == 0 ? "orders.eu" : "orders.us", value, $"customer-{(i % 7).ToString(CultureInfo.InvariantCulture)}");
            sent.Add(value);
        }

        var first = await host.ReadQueueAsync("fifo");
        Assert.Equal(sent, first.Select(m => Text(m.Message.Value)));
        Assert.Equal(Enumerable.Range(0, 300).Select(i => (long)i), first.Select(m => m.Offset)); // from offset 0
        Assert.Equal(sent, await host.ValuesAsync("fifo")); // a second replay

        await host.StopAsync();
        await using var restarted = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { BackgroundServices = false, Reuse = host });
        var replay = await restarted.ReadQueueAsync("fifo");
        Assert.Equal(sent, replay.Select(m => Text(m.Message.Value)));
        Assert.Equal(first.Select(m => m.RoutingKey), replay.Select(m => m.RoutingKey));
    }

    [Fact]
    public async Task A_partitioned_queue_keeps_per_key_order_through_a_live_split_of_the_queue()
    {
        await using var host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { BackgroundServices = false });
        await host.DeclareExchangeAsync("orders", ExchangeType.Fanout);
        var queue = await host.DeclareQueueAsync("parted", partitions: 2);
        await host.BindQueueAsync("orders", "parted", new Messaging.Exchanges.BindingRule.Fanout());

        for (var i = 0; i < 200; i++)
            await host.PublishOkAsync("orders", "", $"key-{(i % 10).ToString("D4", CultureInfo.InvariantCulture)}:{(i / 10).ToString(CultureInfo.InvariantCulture)}", TopicTestKit.Key(i % 10));
        var topic = await host.TopicAsync(queue.TopicName);
        var split = await host.SplitAsync(queue.TopicName, topic.Layout.Active[0].Id);
        Assert.True(split.IsSuccess, split.IsFailure ? split.Error.Message : null);
        for (var i = 200; i < 400; i++)
            await host.PublishOkAsync("orders", "", $"key-{(i % 10).ToString("D4", CultureInfo.InvariantCulture)}:{(i / 10).ToString(CultureInfo.InvariantCulture)}", TopicTestKit.Key(i % 10));

        var messages = await host.ReadQueueAsync("parted");
        Assert.Equal(400, messages.Count);
        TopicTestKit.AssertPerKeyOrder(messages.Select(m => new Broker.TopicRecord(m.PartitionId, m.Message)), expectedPerKey: 40);
    }
}
