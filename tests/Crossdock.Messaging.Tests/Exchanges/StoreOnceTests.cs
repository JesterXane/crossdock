using Crossdock.Messaging.Broker;
using Crossdock.Messaging.Exchanges;
using Crossdock.Messaging.Exchanges.StoreOnce;
using Crossdock.Messaging.Storage;
using static Crossdock.Messaging.Tests.ExchangeTestKit;

namespace Crossdock.Messaging.Tests.Exchanges;

/// <summary>Store once: a routed message is written once to its exchange's log; each queue holds a 25-byte pointer to it.</summary>
public sealed class StoreOnceTests
{
    [Fact]
    public async Task A_fan_out_to_five_queues_writes_one_message_and_five_pointers()
    {
        await using var host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { BackgroundServices = false });
        await host.DeclareExchangeAsync("fan", ExchangeType.Fanout);
        var queues = new List<QueueDefinition>();
        for (var i = 1; i <= 5; i++)
        {
            queues.Add(await host.DeclareQueueAsync($"q{i}"));
            await host.BindQueueAsync("fan", $"q{i}", new BindingRule.Fanout());
        }

        var body = new string('x', 10_000);
        var routed = await host.PublishOkAsync("fan", "orders.created", body, "order-42", ("source", "test"));

        // The exchange log: one message, plus its routing key and manifest in the same batch.
        var exchangeLog = (await host.TopicAsync(ExchangeNames.ExchangeTopic("fan"))).Handles.Single().Log!;
        var stored = TestRecords.ReadAll(exchangeLog);
        Assert.Equal(3, stored.Count);
        var message = Assert.Single(stored, r => !r.IsReserved);
        Assert.Equal(routed.ExchangeOffset, message.Offset);
        Assert.Equal(body, Text(message.Value));
        Assert.Equal("order-42", Text(message.Key));
        Assert.Equal("test", Text(Assert.Single(message.Headers).Value)); // the user's headers stay untouched
        Assert.Equal("orders.created", DeliveryBatch.DecodeRoutingKey(Assert.Single(stored, r => r.Attributes == RecordAttributes.RoutingKey).Value));
        Assert.Equal(queues.Select(q => q.Id), DeliveryBatch.DecodeManifest(Assert.Single(stored, r => r.Attributes == RecordAttributes.Manifest).Value));

        // Each queue: one pointer record of 25 bytes, with the message's key and timestamp and no headers.
        long pointerBytes = 0;
        foreach (var queue in queues)
        {
            var log = (await host.TopicAsync(queue.TopicName)).Handles.Single().Log!;
            var pointer = Assert.Single(TestRecords.ReadAll(log));
            Assert.True(pointer.IsPointer);
            Assert.Equal(PointerRecord.Size, pointer.Value!.Length);
            Assert.Equal(new ExchangePosition(routed.ExchangePartitionId, routed.ExchangeOffset), PointerRecord.Decode(pointer.Value));
            Assert.Equal("order-42", Text(pointer.Key));
            Assert.Equal(message.Timestamp, pointer.Timestamp);
            Assert.Empty(pointer.Headers);
            pointerBytes += log.Size;
        }

        // Bytes: one copy of the 10 KB body, and five pointers of about a hundred bytes each (batch header included).
        Assert.True(exchangeLog.Size < 10_400, $"exchange log {exchangeLog.Size} bytes");
        Assert.True(pointerBytes < 5 * 120, $"pointers {pointerBytes} bytes");

        // Readers of the queues get the real message back.
        foreach (var queue in queues)
        {
            var read = Assert.Single(await host.ReadQueueAsync(queue.Name));
            Assert.Equal(body, Text(read.Message.Value));
            Assert.Equal("orders.created", read.RoutingKey);
        }
    }

    [Fact]
    public async Task Pointer_batches_carry_attribute_bit_15_and_manifests_record_attribute_bit_0_on_disk()
    {
        await using var host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { BackgroundServices = false });
        await host.DeclareExchangeAsync("fan", ExchangeType.Fanout);
        var queue = await host.DeclareQueueAsync("q");
        await host.BindQueueAsync("fan", "q", new BindingRule.Fanout());
        await host.PublishOkAsync("fan", "rk", "v");

        var queueLog = (await host.TopicAsync(queue.TopicName)).Handles.Single().Log!;
        var queueHeader = queueLog.Segments[0].BatchHeaders().Single().Header;
        Assert.Equal(unchecked((short)0x8000), queueHeader.Attributes);

        var exchangeLog = (await host.TopicAsync(ExchangeNames.ExchangeTopic("fan"))).Handles.Single().Log!;
        Assert.Equal(0, exchangeLog.Segments[0].BatchHeaders().Single().Header.Attributes);
        Assert.Equal([RecordAttributes.None, RecordAttributes.RoutingKey, RecordAttributes.Manifest], TestRecords.ReadAll(exchangeLog).Select(r => r.Attributes));
    }

    [Fact]
    public void The_pointer_value_is_version_1_then_the_partition_guid_in_rfc_4122_order_then_the_offset_big_endian()
    {
        var position = new ExchangePosition(Guid.Parse("00112233-4455-6677-8899-aabbccddeeff"), 0x0102030405060708);

        var bytes = PointerRecord.Encode(position);

        Assert.Equal(
            [0x01, 0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08],
            bytes);
        Assert.Equal(position, PointerRecord.Decode(bytes));
        Assert.Throws<LogCorruptionException>(() => PointerRecord.Decode(bytes.AsSpan(0, 24)));
        bytes[0] = 2;
        Assert.Throws<LogCorruptionException>(() => PointerRecord.Decode(bytes));
    }

    [Fact]
    public async Task Readers_of_an_exchange_log_skip_the_routing_key_and_manifest_records()
    {
        await using var host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { BackgroundServices = false });
        await host.DeclareExchangeAsync("fan", ExchangeType.Fanout);
        await host.DeclareQueueAsync("q");
        await host.BindQueueAsync("fan", "q", new BindingRule.Fanout());
        for (var i = 0; i < 10; i++)
            await host.PublishOkAsync("fan", "rk", $"m{i}");

        var reader = await host.Get<MessageBroker>().OpenReaderAsync(ExchangeNames.ExchangeTopic("fan"));
        var records = reader!.Poll();

        Assert.Equal(Enumerable.Range(0, 10).Select(i => $"m{i}"), records.Select(r => Text(r.Record.Value)));
    }
}
