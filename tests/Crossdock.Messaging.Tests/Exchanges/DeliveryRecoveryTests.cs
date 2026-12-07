using Crossdock.Messaging.Exchanges;
using Crossdock.Messaging.Exchanges.StoreOnce;
using Crossdock.Messaging.Storage;

namespace Crossdock.Messaging.Tests.Exchanges;

/// <summary>
/// Atomic delivery, step by step: a delivery batch stored in the exchange log with only some of its pointers (what a crash
/// mid-fan-out leaves) gets the missing pointers when the broker starts again, and none twice.
/// </summary>
public sealed class DeliveryRecoveryTests
{
    private static readonly string[] Queues = ["q1", "q2", "q3"];

    private static async Task<(MessagingTestHost Host, List<QueueDefinition> Queues)> StartAsync()
    {
        var host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { BackgroundServices = false });
        await host.DeclareExchangeAsync("fan", ExchangeType.Fanout);
        var queues = new List<QueueDefinition>();
        foreach (var name in Queues)
        {
            queues.Add(await host.DeclareQueueAsync(name));
            await host.BindQueueAsync("fan", name, new BindingRule.Fanout());
        }

        await host.PublishOkAsync("fan", "rk", "complete");
        return (host, queues);
    }

    /// <summary>Writes a delivery batch for "interrupted" and pointers to the first <paramref name="pointers"/> queues only.</summary>
    private static async Task InterruptDeliveryAsync(MessagingTestHost host, List<QueueDefinition> queues, int pointers)
    {
        var log = (await host.TopicAsync(ExchangeNames.ExchangeTopic("fan"))).Handles.Single();
        var message = ExchangeTestKit.Message("interrupted", "key-1");
        var append = log.Log!.Append(DeliveryBatch.Build(message, 1_700_000_000_000, "rk", [.. queues.Select(q => q.Id)]));
        Assert.True(append.IsSuccess);
        var position = new ExchangePosition(log.Id, append.Value.BaseOffset);
        foreach (var queue in queues.Take(pointers))
        {
            var topic = await host.TopicAsync(queue.TopicName);
            Assert.True((await topic.PublishAsync([PointerRecord.For(position, message.Key, 1_700_000_000_000)], default, RecordBatch.PointerBatch)).IsSuccess);
        }
    }

    [Theory]
    [InlineData(0, 3)]
    [InlineData(1, 2)]
    [InlineData(2, 1)]
    [InlineData(3, 0)]
    public async Task A_restart_writes_the_missing_pointers_of_the_last_delivery_and_no_pointer_twice(int written, int expectedRewritten)
    {
        var (host, queues) = await StartAsync();
        await using (host)
        {
            await InterruptDeliveryAsync(host, queues, written);
            await host.StopAsync();

            await using var restarted = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { BackgroundServices = false, Reuse = host });
            var recovery = Assert.Single(restarted.Get<ExchangeBroker>().Recoveries);
            Assert.Equal(expectedRewritten, recovery.PointersRewritten);
            foreach (var name in Queues)
                Assert.Equal(["complete", "interrupted"], await restarted.ValuesAsync(name));
        }
    }

    [Fact]
    public async Task A_rewritten_pointer_gets_its_lane_and_its_expiry_from_the_stored_message()
    {
        await using var host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { BackgroundServices = false });
        await host.DeclareExchangeAsync("fan", ExchangeType.Fanout);
        Assert.True((await host.ExchangeAsync(c => c.HandleAsync(new DeclareQueue("lanes", Config: TestConfigs.Small(), Lanes: Crossdock.Messaging.Groups.Priority.LaneWeights.Default)))).IsSuccess);
        await host.BindQueueAsync("fan", "lanes", new BindingRule.Fanout());
        await host.PublishOkAsync("fan", "rk", "complete");
        var queue = host.Get<ExchangeBroker>().FindQueue("lanes")!.Definition;

        // A stored message published with a lane and a TTL, whose pointer a crash never wrote.
        var log = (await host.TopicAsync(ExchangeNames.ExchangeTopic("fan"))).Handles.Single();
        var expiresAt = 1_900_000_000_000L;
        var message = ExchangeTestKit.Message("interrupted", "key-1") with
        {
            Headers =
            [
                new RecordHeader(Crossdock.Messaging.Scheduling.ReservedHeaders.ExpiresAt, Crossdock.Messaging.Scheduling.ReservedHeaders.EncodeExpiry(expiresAt)),
                new RecordHeader(Crossdock.Messaging.Scheduling.ReservedHeaders.Lane, [(byte)Crossdock.Messaging.Groups.Priority.PriorityLane.High]),
            ],
        };
        Assert.True(log.Log!.Append(DeliveryBatch.Build(message, 1_700_000_000_000, "rk", [queue.Id])).IsSuccess);
        await host.StopAsync();

        await using var restarted = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { BackgroundServices = false, Reuse = host });
        Assert.Equal(1, Assert.Single(restarted.Get<ExchangeBroker>().Recoveries).PointersRewritten);
        var pointer = Crossdock.Messaging.Tests.Scheduling.SchedulingTestKit.Records(await restarted.TopicAsync(queue.TopicName))[^1];
        Assert.Equal(Crossdock.Messaging.Groups.Priority.PriorityLane.High, Crossdock.Messaging.Scheduling.ReservedHeaders.LaneOf(pointer.Headers));
        Assert.Equal(expiresAt, Crossdock.Messaging.Scheduling.ReservedHeaders.ExpiryOf(pointer.Headers));
    }

    [Fact]
    public async Task Recovery_works_without_a_checkpoint_and_a_second_start_changes_nothing()
    {
        var (host, queues) = await StartAsync();
        await using (host)
        {
            await InterruptDeliveryAsync(host, queues, 1);
            var partition = (await host.TopicAsync(ExchangeNames.ExchangeTopic("fan"))).Handles.Single();
            await host.StopAsync();
            File.Delete(Path.Combine(partition.Directory, DeliveryCheckpoint.FileName));

            await using (var first = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { BackgroundServices = false, Reuse = host }))
                Assert.Equal(2, Assert.Single(first.Get<ExchangeBroker>().Recoveries).PointersRewritten);

            await using var second = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { BackgroundServices = false, Reuse = host });
            Assert.Equal(0, Assert.Single(second.Get<ExchangeBroker>().Recoveries).PointersRewritten);
            foreach (var name in Queues)
                Assert.Equal(["complete", "interrupted"], await second.ValuesAsync(name));
        }
    }

    [Fact]
    public void The_delivery_checkpoint_is_an_offset_and_its_crc32c()
    {
        using var dir = new TempDirectory();
        Assert.Null(DeliveryCheckpoint.Read(dir.Path));

        DeliveryCheckpoint.Write(dir.Path, 12345);
        var bytes = File.ReadAllBytes(Path.Combine(dir.Path, DeliveryCheckpoint.FileName));

        Assert.Equal(12, bytes.Length);
        Assert.Equal(12345, DeliveryCheckpoint.Read(dir.Path));
        bytes[3] ^= 1;
        File.WriteAllBytes(Path.Combine(dir.Path, DeliveryCheckpoint.FileName), bytes);
        Assert.Null(DeliveryCheckpoint.Read(dir.Path)); // a bad checksum means "no checkpoint": recovery reads from the log start
    }
}
