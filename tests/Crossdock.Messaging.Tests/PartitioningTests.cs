using System.Collections.Concurrent;
using System.Text;
using Crossdock.Messaging.Broker;
using Crossdock.Messaging.Storage;
using Crossdock.Messaging.Topics;
using static Crossdock.Messaging.Tests.TopicTestKit;

namespace Crossdock.Messaging.Tests;

/// <summary>The ticket's "Done when": per-key order across partitions, and across a live split and merge.</summary>
public sealed class PartitioningTests : IAsyncLifetime
{
    private MessagingTestHost _host = null!;

    public async Task InitializeAsync() => _host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { BackgroundServices = false });

    public async Task DisposeAsync() => await _host.DisposeAsync();

    [Fact]
    public async Task Done_when_100000_messages_across_1000_keys_to_8_partitions_read_back_in_order_per_key()
    {
        await _host.CreateTopicAsync("orders", 8);
        var broker = _host.Get<MessageBroker>();

        var batch = new List<AppendRecord>();
        for (var i = 0; i < 100_000; i++)
        {
            batch.Add(Message(i % 1000, i / 1000));
            if (batch.Count == 500)
            {
                Assert.True((await broker.PublishAsync("orders", batch)).IsSuccess);
                batch = [];
            }
        }

        var topic = await _host.TopicAsync("orders");
        Assert.Equal(8, topic.Layout.Active.Count);
        Assert.True(HashRange.TileTheSpace(topic.Layout.Active.Select(p => p.Range)));

        var reader = (await broker.OpenReaderAsync("orders"))!;
        var records = ReadAtLeast(reader, 100_000);
        Assert.Equal(100_000, records.Count);
        Assert.Empty(reader.Poll());
        AssertPerKeyOrder(records, expectedPerKey: 100);
        Assert.Equal(1000, records.Select(r => Parse(r.Record).Key).Distinct().Count());

        // Stable hashing: every record of a key is in the one partition whose range holds the key's hash.
        foreach (var group in records.GroupBy(r => Parse(r.Record).Key))
        {
            var partition = Assert.Single(group.Select(r => r.PartitionId).Distinct());
            Assert.True(topic.Layout.Find(partition)!.Range.Contains(KeyHash.Of(Encoding.UTF8.GetBytes(group.Key))));
        }

        // Every partition got a share (1,000 keys over 8 equal ranges).
        Assert.Equal(8, records.Select(r => r.PartitionId).Distinct().Count());
    }

    [Fact]
    public async Task Done_when_a_live_split_from_8_to_16_and_a_merge_back_to_8_lose_nothing_duplicate_nothing_and_keep_per_key_order()
    {
        await _host.CreateTopicAsync("live", 8);
        var broker = _host.Get<MessageBroker>();
        var topic = await _host.TopicAsync("live");
        var original = topic.Layout.Active.ToList();

        using var stop = new CancellationTokenSource();
        var acknowledged = new ConcurrentDictionary<(string Key, int Sequence), RecordPosition>();
        var produced = 0;
        var producer = Task.Run(async () =>
        {
            var sequence = new int[1000];
            var random = new Random(157);
            while (!stop.IsCancellationRequested)
            {
                var batch = new List<AppendRecord>();
                for (var i = 0; i < 100; i++)
                {
                    var key = random.Next(1000);
                    batch.Add(Message(key, sequence[key]++));
                }

                var result = await broker.PublishAsync("live", batch);
                Assert.True(result.IsSuccess);
                for (var i = 0; i < batch.Count; i++)
                    Assert.True(acknowledged.TryAdd(Parse(new LogRecord(0, 0, batch[i].Key, batch[i].Value, [])), result.Value.Positions[i]));
                Interlocked.Add(ref produced, batch.Count);
            }
        });

        var consumed = new List<TopicRecord>();
        var consumerStop = new CancellationTokenSource();
        var consumer = Task.Run(() =>
        {
            var reader = new TopicReader(topic, HashRange.Full);
            var next = new Dictionary<string, int>();
            while (!consumerStop.IsCancellationRequested)
            {
                var batch = reader.Poll(2_000);
                foreach (var record in batch)
                {
                    var (key, sequence) = Parse(record.Record);
                    // Per-key order, checked as the consumer reads: each key's next sequence number, no gap, no repeat.
                    Assert.Equal(next.GetValueOrDefault(key), sequence);
                    next[key] = sequence + 1;
                    consumed.Add(record);
                }

                if (batch.Count == 0)
                    Thread.Sleep(1);
            }
        });

        await WaitForAsync(() => Volatile.Read(ref produced) >= 20_000);

        // Split each of the 8 partitions in two, one after another, while both tasks run.
        var children = new List<PartitionInfo>();
        foreach (var parent in original)
        {
            var split = await _host.SplitAsync("live", parent.Id);
            Assert.True(split.IsSuccess);
            children.AddRange(split.Value.Created);
            await WaitForAsync(() => Volatile.Read(ref produced) >= 20_000 + (children.Count * 1_000));
        }

        Assert.Equal(16, topic.Layout.Active.Count);
        Assert.True(HashRange.TileTheSpace(topic.Layout.Active.Select(p => p.Range)));
        Assert.All(original, p => Assert.False(topic.Layout.Find(p.Id)!.IsActive));
        var producedAtSixteen = Volatile.Read(ref produced);
        await WaitForAsync(() => Volatile.Read(ref produced) >= producedAtSixteen + 20_000);

        // Merge the two children of each original partition back into one.
        foreach (var pair in children.Chunk(2))
        {
            var merge = await _host.MergeAsync("live", pair[0].Id, pair[1].Id);
            Assert.True(merge.IsSuccess);
        }

        Assert.Equal(8, topic.Layout.Active.Count);
        Assert.True(HashRange.TileTheSpace(topic.Layout.Active.Select(p => p.Range)));
        Assert.Equal(original.Select(p => p.Range), topic.Layout.Active.Select(p => p.Range));
        var producedAtEight = Volatile.Read(ref produced);
        await WaitForAsync(() => Volatile.Read(ref produced) >= producedAtEight + 20_000);

        await stop.CancelAsync();
        await producer;
        var total = acknowledged.Count;
        await WaitForAsync(() => Volatile.Read(ref consumed).Count >= total || consumer.IsCompleted);
        await consumerStop.CancelAsync();
        await consumer;

        // No loss: every acknowledged message was read. No duplicates: each one is in the logs exactly once.
        Assert.Equal(total, consumed.Count);
        Assert.Equal(acknowledged.Keys.Order(), consumed.Select(r => Parse(r.Record)).Order());
        var stored = ReadEveryLog(topic);
        Assert.Equal(total, stored.Count);
        Assert.Equal(total, stored.Select(r => Parse(r.Record)).Distinct().Count());
        foreach (var record in stored)
            Assert.Equal(new RecordPosition(record.PartitionId, record.Record.Offset), acknowledged[Parse(record.Record)]);

        // Per-key order held throughout, and every sealed partition holds nothing at or past its end offset.
        AssertPerKeyOrder(consumed);
        Assert.Equal(24, topic.Layout.Partitions.Count(p => !p.IsActive));
        foreach (var partition in topic.Layout.Partitions.Where(p => !p.IsActive))
            Assert.Equal(partition.Seal!.EndOffset, topic.Handle(partition.Id)!.Log!.LogEndOffset);
    }

    [Fact]
    public async Task Keyless_messages_spread_evenly_over_the_partitions_with_the_sticky_partitioner()
    {
        await _host.CreateTopicAsync("keyless", 8, SmallSegments(1024 * 1024));
        var broker = _host.Get<MessageBroker>();
        var value = new byte[100];
        for (var i = 0; i < 1000; i++)
            Assert.True((await broker.PublishAsync("keyless", Enumerable.Range(0, 100).Select(_ => new AppendRecord(null, value)).ToList())).IsSuccess);

        var topic = await _host.TopicAsync("keyless");
        var counts = topic.Layout.Active.Select(p => topic.Handle(p.Id)!.Log!.LogEndOffset).ToList();
        Assert.Equal(100_000, counts.Sum());
        var mean = counts.Average();
        Assert.All(counts, c => Assert.InRange(c, mean * 0.6, mean * 1.4));
    }

    [Fact]
    public void The_sticky_partitioner_fills_a_batch_then_moves_on_and_spreads_evenly_over_time()
    {
        var handles = HashRange.Full.Divide(8)
            .Select(r => new PartitionHandle(new PartitionInfo(Guid.CreateVersion7(), r, DateTime.UtcNow, null, []), "", null, new Autoscaling.PartitionLoad(0)))
            .ToList();
        var map = new PartitionMap(0, handles);
        var sticky = new StickyPartitioner(16 * 1024, new Random(480));

        var counts = handles.ToDictionary(h => h.Id, _ => 0L);
        var runs = new List<int>();
        Guid? last = null;
        for (var i = 0; i < 1_000_000; i++)
        {
            var handle = sticky.Next(map, 128);
            counts[handle.Id]++;
            if (handle.Id == last)
            {
                runs[^1]++;
            }
            else
            {
                runs.Add(1);
                last = handle.Id;
            }
        }

        // Each batch holds exactly 16 KiB of 128-byte records before the partitioner moves to another partition.
        Assert.All(runs.Take(runs.Count - 1), r => Assert.Equal(128, r));
        var mean = counts.Values.Average();
        Assert.All(counts.Values, c => Assert.InRange(c, mean * 0.9, mean * 1.1));
    }

    [Fact]
    public void Key_hashing_is_stable_xxHash64_and_routes_each_key_to_the_partition_whose_range_holds_it()
    {
        // xxHash64 reference values (seed 0).
        Assert.Equal(0xEF46DB3751D8E999UL, KeyHash.Of([]));
        Assert.Equal(KeyHash.Of("key-0001"u8), KeyHash.Of(Encoding.UTF8.GetBytes("key-0001")));

        var handles = HashRange.Full.Divide(8)
            .Select(r => new PartitionHandle(new PartitionInfo(Guid.CreateVersion7(), r, DateTime.UtcNow, null, []), "", null, new Autoscaling.PartitionLoad(0)))
            .ToList();
        var map = new PartitionMap(0, handles);
        for (var k = 0; k < 1000; k++)
        {
            var hash = KeyHash.Of(Encoding.UTF8.GetBytes(Key(k)));
            var routed = map.Route(hash);
            Assert.True(routed.Info.Range.Contains(hash));
            Assert.Same(routed, map.Route(KeyHash.Of(Encoding.UTF8.GetBytes(Key(k)))));
        }

        Assert.Same(handles[0], map.Route(0));
        Assert.Same(handles[^1], map.Route(ulong.MaxValue));
        Assert.Same(handles[1], map.Route(handles[1].Info.Range.Start));
        Assert.Same(handles[0], map.Route(handles[1].Info.Range.Start - 1));
    }

    private static async Task WaitForAsync(Func<bool> condition)
    {
        var deadline = DateTime.UtcNow + TimeSpan.FromSeconds(60);
        while (!condition())
        {
            Assert.True(DateTime.UtcNow < deadline, "Timed out waiting.");
            await Task.Delay(5);
        }
    }
}
