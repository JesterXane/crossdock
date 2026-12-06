using System.Globalization;
using Crossdock.Messaging.Exchanges;
using Crossdock.Messaging.Storage;

namespace Crossdock.Messaging.Tests.Exchanges;

/// <summary>
/// Done-when, consistent-hash exchange: each message goes to exactly one bound queue, chosen by the xxHash64 of its routing
/// key on a ring weighted by binding weight; the same key always goes to the same queue, and a new binding moves only the
/// keys it takes over.
/// </summary>
public sealed class ConsistentHashExchangeTests
{
    private static string RoutingKey(int i) => "order-" + i.ToString(CultureInfo.InvariantCulture);

    [Fact]
    public async Task Each_message_goes_to_one_queue_and_a_key_always_to_the_same_queue()
    {
        await using var host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { BackgroundServices = false });
        await host.DeclareExchangeAsync("spread", ExchangeType.ConsistentHash);
        foreach (var queue in new[] { "w1", "w2", "w3" })
        {
            await host.DeclareQueueAsync(queue);
            await host.BindQueueAsync("spread", queue, new BindingRule.Weight(50));
        }

        var first = new Dictionary<string, string>();
        for (var round = 0; round < 2; round++)
        {
            for (var i = 0; i < 60; i++)
            {
                var routed = await host.PublishOkAsync("spread", RoutingKey(i), $"{RoutingKey(i)}#{round}");
                var queue = Assert.Single(routed.Queues).Queue;
                if (round == 0)
                    first[RoutingKey(i)] = queue;
                else
                    Assert.Equal(first[RoutingKey(i)], queue);
            }
        }

        var total = 0;
        foreach (var queue in new[] { "w1", "w2", "w3" })
        {
            var values = await host.ValuesAsync(queue);
            Assert.NotEmpty(values);
            Assert.All(values, v => Assert.Equal(queue, first[v[..v.IndexOf('#', StringComparison.Ordinal)]]));
            total += values.Count;
        }

        Assert.Equal(120, total);
    }

    [Fact]
    public async Task Messages_spread_in_proportion_to_the_binding_weights()
    {
        await using var host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { BackgroundServices = false });
        await host.DeclareExchangeAsync("spread", ExchangeType.ConsistentHash);
        var weights = new Dictionary<string, int> { ["light"] = 100, ["medium"] = 200, ["heavy"] = 300 };
        var ids = new Dictionary<Guid, string>();
        foreach (var (queue, weight) in weights)
        {
            ids[(await host.DeclareQueueAsync(queue)).Id] = queue;
            await host.BindQueueAsync("spread", queue, new BindingRule.Weight(weight));
        }

        var broker = host.Get<ExchangeBroker>();
        var state = await broker.GetStateAsync("spread") ?? throw new InvalidOperationException();
        var counts = weights.Keys.ToDictionary(k => k, _ => 0);
        const int Keys = 60_000;
        for (var i = 0; i < Keys; i++)
            counts[ids[Assert.Single(await broker.ResolveAsync(state, RoutingKey(i), []))]]++;

        foreach (var (queue, weight) in weights)
        {
            var share = (double)counts[queue] / Keys;
            var expected = weight / 600.0;
            Assert.True(Math.Abs(share - expected) < 0.05, string.Create(CultureInfo.InvariantCulture, $"{queue}: share {share:F3}, expected {expected:F3}"));
        }
    }

    [Fact]
    public async Task A_new_binding_only_takes_keys_and_a_restart_keeps_the_mapping()
    {
        await using var host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { BackgroundServices = false });
        await host.DeclareExchangeAsync("spread", ExchangeType.ConsistentHash);
        var names = new Dictionary<Guid, string>();
        foreach (var queue in new[] { "a", "b", "c", "d" })
            names[(await host.DeclareQueueAsync(queue)).Id] = queue;
        foreach (var queue in new[] { "a", "b", "c" })
            await host.BindQueueAsync("spread", queue, new BindingRule.Weight(100));

        const int Keys = 20_000;
        var before = await MapAsync(host, names, Keys);
        await host.BindQueueAsync("spread", "d", new BindingRule.Weight(100));
        var after = await MapAsync(host, names, Keys);

        var moved = Enumerable.Range(0, Keys).Where(i => before[i] != after[i]).ToList();
        Assert.All(moved, i => Assert.Equal("d", after[i])); // keys only move to the new queue
        var share = (double)moved.Count / Keys;
        Assert.True(share is > 0.15 and < 0.35, string.Create(CultureInfo.InvariantCulture, $"{share:F3} of the keys moved; about 0.25 expected"));

        await host.StopAsync();
        await using var restarted = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { BackgroundServices = false, Reuse = host });
        Assert.Equal(after, await MapAsync(restarted, names, Keys));
    }

    private static async Task<string[]> MapAsync(MessagingTestHost host, Dictionary<Guid, string> names, int keys)
    {
        var broker = host.Get<ExchangeBroker>();
        await broker.EnsureInitializedAsync();
        var state = await broker.GetStateAsync("spread") ?? throw new InvalidOperationException();
        var map = new string[keys];
        for (var i = 0; i < keys; i++)
            map[i] = names[Assert.Single(await broker.ResolveAsync(state, RoutingKey(i), Array.Empty<RecordHeader>()))];
        return map;
    }
}
