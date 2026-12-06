using Crossdock.Messaging.Exchanges;
using Crossdock.Messaging.Storage;

namespace Crossdock.Messaging.Tests.Exchanges;

/// <summary>
/// The retention hold: an exchange log segment is never deleted while a queue's retained pointer references it; once the
/// queues' own retention has expired those pointers, the cleaner deletes it.
/// </summary>
public sealed class RetentionHoldTests
{
    private static readonly LogConfig Tiny = new() { SegmentBytes = 2048, IndexIntervalBytes = 256, RetentionMs = 60 * 60 * 1000 };

    private static async Task<MessagingTestHost> StartAsync(ManualTimeProvider clock) =>
        await MessagingTestHost.StartAsync(new MessagingTestHostOptions { BackgroundServices = false, Time = clock });

    private static async Task PublishAsync(MessagingTestHost host, int count, string prefix)
    {
        for (var i = 0; i < count; i++)
            await host.PublishOkAsync("fan", "", $"{prefix}{i}:{new string('.', 150)}");
    }

    private static PartitionLog ExchangeLog(MessagingTestHost host) =>
        host.Get<ExchangeBroker>().ExchangeLogs.Single(t => t.Name == ExchangeNames.ExchangeTopic("fan")).Handles.Single().Log!;

    [Fact]
    public async Task The_exchange_log_is_kept_under_live_pointers_and_cleaned_once_the_queue_pointers_expire()
    {
        var clock = new ManualTimeProvider();
        await using var host = await StartAsync(clock);
        await host.DeclareExchangeAsync("fan", ExchangeType.Fanout, config: Tiny with { RetentionMs = 1 });
        await host.DeclareQueueAsync("short", config: Tiny);
        await host.BindQueueAsync("fan", "short", new BindingRule.Fanout());
        await PublishAsync(host, 60, "old");
        var exchange = ExchangeLog(host);
        var segmentsBefore = exchange.Segments.Count;
        Assert.True(segmentsBefore > 4, $"{segmentsBefore} segments");

        // Well past the exchange config's own 1 ms retention: the exchange log has none, only the hold, and the pointers are live.
        clock.Advance(TimeSpan.FromMinutes(30));
        host.Get<LogCleanerService>().RunOnce();
        Assert.Equal(0, exchange.LogStartOffset);
        Assert.Equal(segmentsBefore, exchange.Segments.Count);

        // Past the queue's retention: its closed segments go, and the exchange segments only they referenced go too.
        clock.Advance(TimeSpan.FromHours(2));
        await PublishAsync(host, 3, "new");
        host.Get<LogCleanerService>().RunOnce();

        var remaining = await host.ReadQueueAsync("short");
        Assert.True(exchange.LogStartOffset > 0, "the hold should have released the old exchange segments");
        Assert.True(exchange.Segments.Count < segmentsBefore);
        Assert.Contains(remaining, m => ExchangeTestKit.Text(m.Message.Value).StartsWith("new", StringComparison.Ordinal));
        Assert.All(remaining, m => Assert.True(m.Source!.Value.Offset >= exchange.LogStartOffset)); // every live pointer still resolves
    }

    [Fact]
    public async Task One_queue_with_longer_retention_holds_the_segments_until_it_is_deleted()
    {
        var clock = new ManualTimeProvider();
        await using var host = await StartAsync(clock);
        await host.DeclareExchangeAsync("fan", ExchangeType.Fanout, config: Tiny);
        await host.DeclareQueueAsync("short", config: Tiny);
        await host.DeclareQueueAsync("long", config: Tiny with { RetentionMs = 30L * 24 * 60 * 60 * 1000 });
        await host.BindQueueAsync("fan", "short", new BindingRule.Fanout());
        await host.BindQueueAsync("fan", "long", new BindingRule.Fanout());
        await PublishAsync(host, 60, "m");
        var exchange = ExchangeLog(host);
        var segmentsBefore = exchange.Segments.Count;

        clock.Advance(TimeSpan.FromHours(2));
        await PublishAsync(host, 3, "new");
        var report = host.Get<ExchangeBroker>().ApplyRetentionHolds();
        host.Get<LogCleanerService>().RunOnce();
        Assert.Equal(0, report.SegmentsDeleted);
        Assert.Equal(0, exchange.LogStartOffset); // "long" still points at the first message
        Assert.Equal(63, (await host.ReadQueueAsync("long")).Count);
        Assert.True((await host.ReadQueueAsync("short")).Count < 63);

        var deleted = await host.ExchangeAsync(c => c.HandleAsync(new DeleteQueue("long")));
        Assert.True(deleted.IsSuccess);
        host.Get<LogCleanerService>().RunOnce();
        Assert.True(exchange.LogStartOffset > 0);
        Assert.True(exchange.Segments.Count < segmentsBefore);
    }

    [Fact]
    public async Task A_deleted_exchange_keeps_its_log_until_no_pointer_references_it()
    {
        var clock = new ManualTimeProvider();
        await using var host = await StartAsync(clock);
        await host.DeclareExchangeAsync("fan", ExchangeType.Fanout, config: Tiny);
        await host.DeclareQueueAsync("q", config: Tiny);
        await host.BindQueueAsync("fan", "q", new BindingRule.Fanout());
        await PublishAsync(host, 5, "m");
        var broker = host.Get<ExchangeBroker>();

        Assert.True((await host.ExchangeAsync(c => c.HandleAsync(new DeleteExchange("fan")))).IsSuccess);
        host.Get<LogCleanerService>().RunOnce();
        Assert.Empty(await broker.DeleteDrainedExchangeLogsAsync());
        Assert.Equal(5, (await host.ReadQueueAsync("q")).Count); // the queue still replays

        Assert.True((await host.ExchangeAsync(c => c.HandleAsync(new DeleteQueue("q")))).IsSuccess);
        host.Get<LogCleanerService>().RunOnce();
        Assert.Equal([ExchangeNames.ExchangeTopic("fan")], await broker.DeleteDrainedExchangeLogsAsync());
        Assert.Null(await host.Get<Broker.MessageBroker>().GetTopicAsync(ExchangeNames.ExchangeTopic("fan")));
    }
}
