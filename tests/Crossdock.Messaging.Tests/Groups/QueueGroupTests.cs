using Crossdock.Messaging.Exchanges;
using Crossdock.Messaging.Groups;
using Crossdock.Messaging.Storage;

namespace Crossdock.Messaging.Tests.Groups;

/// <summary>
/// Groups reading MSG 3 queues: pointers are resolved before delivery, acks work as for topics, and consumed retention
/// deletes the queue segments every group has committed past, which releases the exchange log's retention hold.
/// </summary>
public sealed class QueueGroupTests : IAsyncLifetime
{
    private static readonly LogConfig Tiny = new() { SegmentBytes = 2048, IndexIntervalBytes = 256 };
    private MessagingTestHost _host = null!;

    public async Task InitializeAsync() =>
        _host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { BackgroundServices = false });

    public async Task DisposeAsync() => await _host.DisposeAsync();

    private async Task PublishAsync(string exchange, int count, string prefix)
    {
        for (var i = 0; i < count; i++)
            await _host.PublishOkAsync(exchange, "picks.east", $"{prefix}{i}:{new string('.', 100)}", key: "k" + (i % 7));
    }

    private PartitionLog Log(string topic) => _host.Get<Broker.MessageBroker>().TryGetOpen(topic)!.Handles.Single().Log!;

    [Fact]
    public async Task A_group_reads_a_queue_with_pointers_resolved_and_per_key_order()
    {
        await _host.DeclareExchangeAsync("orders", ExchangeType.Topic, config: Tiny);
        await _host.DeclareQueueAsync("picks", config: Tiny);
        await _host.BindQueueAsync("orders", "picks", ExchangeTestKit.Key("picks.*"));
        await _host.CreateGroupAsync("pickers", queues: ["picks"]);
        await PublishAsync("orders", 50, "m");

        var member = await _host.JoinAsync("pickers");
        var delivered = await member.DrainAsync();

        Assert.Equal(50, delivered.Count);
        Assert.All(delivered, d => Assert.Equal(("__queue.picks", "picks", "picks.east"), (d.Topic, d.Queue, d.RoutingKey)));
        Assert.All(delivered, d => Assert.False(d.Message.IsPointer));
        foreach (var key in delivered.GroupBy(d => d.KeyText()))
        {
            var numbers = key.Select(d => int.Parse(d.Text()[1..d.Text().IndexOf(':')], System.Globalization.CultureInfo.InvariantCulture)).ToList();
            Assert.Equal(numbers.Order(), numbers);
        }
    }

    [Fact]
    public async Task Consumed_retention_releases_the_exchange_hold_as_every_group_commits_and_no_pointer_dangles()
    {
        await _host.DeclareExchangeAsync("orders", ExchangeType.Fanout, config: Tiny);
        await _host.DeclareQueueAsync("picks", config: Tiny);
        await _host.BindQueueAsync("orders", "picks", new BindingRule.Fanout());
        await _host.DeclareExchangeAsync("audit-in", ExchangeType.Fanout, config: Tiny);
        await _host.DeclareQueueAsync("audit", config: Tiny); // no group reads it: MSG 3 behavior, untouched
        await _host.BindQueueAsync("audit-in", "audit", new BindingRule.Fanout());
        await _host.CreateGroupAsync("fast", queues: ["picks"]);
        await _host.CreateGroupAsync("slow", queues: ["picks"]);
        await PublishAsync("orders", 80, "m");
        await PublishAsync("audit-in", 80, "a");
        var cleaner = _host.Get<LogCleanerService>();
        var queue = Log("__queue.picks");
        var exchange = Log("__exchange.orders");
        var queueSegments = queue.Segments.Count;
        Assert.True(queueSegments > 3, $"{queueSegments} queue segments");

        // One group has consumed everything, the other nothing: nothing can go.
        await (await _host.JoinAsync("fast")).DrainAsync();
        await cleaner.ApplyConsumedRetentionAsync(CancellationToken.None);
        cleaner.RunOnce();
        Assert.Equal((0, 0), (queue.LogStartOffset, exchange.LogStartOffset));

        // The slow group consumes half: the segments below its committed offset go, and their exchange segments with them.
        var slow = await _host.JoinAsync("slow");
        var half = new List<GroupDelivery>();
        while (half.Count < 40)
        {
            var batch = slow.PollOk(max: 1);
            half.AddRange(batch);
            await slow.AckOkAsync(batch);
        }

        await cleaner.ApplyConsumedRetentionAsync(CancellationToken.None);
        cleaner.RunOnce();
        Assert.True(queue.LogStartOffset > 0 && queue.LogStartOffset <= 40, $"queue log start {queue.LogStartOffset}");
        Assert.True(exchange.LogStartOffset > 0, "the hold should have released the consumed exchange segments");

        // No pointer dangles: a replay of the queue resolves every pointer left, and the slow group gets the rest.
        var replay = await _host.ReadQueueAsync("picks");
        Assert.Equal(80 - queue.LogStartOffset, replay.Count);
        Assert.All(replay, m => Assert.True(m.Source!.Value.Offset >= exchange.LogStartOffset));
        var rest = await slow.DrainAsync();
        Assert.Equal(40, rest.Count);
        Assert.Equal(Enumerable.Range(40, 40).Select(i => $"m{i}"), rest.Select(d => d.Text()[..d.Text().IndexOf(':')]).OrderBy(t => int.Parse(t[1..], System.Globalization.CultureInfo.InvariantCulture)));

        // The queue no group reads keeps everything, as in MSG 3.
        Assert.Equal((0, 0), (Log("__queue.audit").LogStartOffset, Log("__exchange.audit-in").LogStartOffset));
        Assert.Equal(80, (await _host.ReadQueueAsync("audit")).Count);
    }
}
