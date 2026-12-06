using System.Collections.Concurrent;
using System.Globalization;
using System.Text;
using Crossdock.Messaging.Broker;
using Crossdock.Messaging.Storage;
using Crossdock.Messaging.Topics;
using static Crossdock.Messaging.Demo.Narrator;

namespace Crossdock.Messaging.Demo.Scenarios;

/// <summary>What the hash-range scenario found.</summary>
internal sealed record HashRangesOutcome(IReadOnlyList<long> MessagesPerPartition, int Keys, bool RangesTile, bool EachKeyInItsRange);

/// <summary>What a live split or merge scenario found.</summary>
internal sealed record LiveRepartitionOutcome(
    int ActiveBefore, int ActiveAfter, int SealedPartitions, bool RangesTile, long Acknowledged, long Read, long OutOfOrder, long Lost, long Duplicated, long SealRetries);

/// <summary>What the per-key order scenario found.</summary>
internal sealed record PerKeyOrderOutcome(long Messages, int Keys, int Partitions, long Read, long OutOfOrder, long Lost, long Duplicated);

/// <summary>Messages of the partition demos: key-0000 to key-0999, each value the key and its sequence number.</summary>
internal static class DemoMessages
{
    public static string Key(int key) => "key-" + key.ToString("D4", CultureInfo.InvariantCulture);

    public static AppendRecord Message(int key, int sequence) =>
        new(Encoding.UTF8.GetBytes(Key(key)), Encoding.UTF8.GetBytes($"{Key(key)}:{sequence.ToString(CultureInfo.InvariantCulture)}"));

    public static (string Key, int Sequence) Parse(LogRecord record)
    {
        var text = Encoding.UTF8.GetString(record.Value!);
        var colon = text.LastIndexOf(':');
        return (text[..colon], int.Parse(text.AsSpan(colon + 1), CultureInfo.InvariantCulture));
    }
}

/// <summary>
/// A producer and a consumer running the whole time. The producer publishes batches of 100 messages over 1,000 keys, each
/// key's sequence numbers counting up; the consumer reads with the lineage-aware reader and checks every key's sequence as
/// it goes. At the end: every acknowledged message read (none lost), none stored twice, none out of order.
/// </summary>
internal sealed class LiveTraffic(MessageBroker broker, TopicLog topic, int batchDelayMs) : IAsyncDisposable
{
    private readonly CancellationTokenSource _stopProducer = new();
    private readonly CancellationTokenSource _stopConsumer = new();
    private readonly ConcurrentDictionary<(string, int), RecordPosition> _acknowledged = new();
    private Task _producer = Task.CompletedTask;
    private Task _consumer = Task.CompletedTask;
    private long _read;
    private long _outOfOrder;
    private long _readTwice;

    public long Acknowledged => _acknowledged.Count;

    public long Read => Interlocked.Read(ref _read);

    public long OutOfOrder => Interlocked.Read(ref _outOfOrder);

    public void Start()
    {
        _producer = Task.Run(async () =>
        {
            var sequence = new int[1000];
            var random = new Random(157);
            while (!_stopProducer.IsCancellationRequested)
            {
                var batch = new List<AppendRecord>(100);
                for (var i = 0; i < 100; i++)
                {
                    var key = random.Next(1000);
                    batch.Add(DemoMessages.Message(key, sequence[key]++));
                }

                var result = await broker.PublishAsync(topic.Name, batch);
                if (result.IsFailure)
                    throw new InvalidOperationException(result.Error.Message);
                for (var i = 0; i < batch.Count; i++)
                    _acknowledged[DemoMessages.Parse(new LogRecord(0, 0, batch[i].Key, batch[i].Value, []))] = result.Value.Positions[i];
                if (batchDelayMs > 0)
                    await Task.Delay(batchDelayMs);
            }
        });

        _consumer = Task.Run(() =>
        {
            var reader = new TopicReader(topic, HashRange.Full);
            var next = new Dictionary<string, int>();
            var seen = new HashSet<(string, int)>();
            while (!_stopConsumer.IsCancellationRequested)
            {
                var records = reader.Poll(5_000);
                foreach (var record in records)
                {
                    var (key, sequence) = DemoMessages.Parse(record.Record);
                    if (!seen.Add((key, sequence)))
                        Interlocked.Increment(ref _readTwice);
                    if (sequence != next.GetValueOrDefault(key))
                        Interlocked.Increment(ref _outOfOrder);
                    next[key] = sequence + 1;
                }

                Interlocked.Add(ref _read, records.Count);
                if (records.Count == 0)
                    Thread.Sleep(2);
            }
        });
    }

    /// <summary>Stops the producer, lets the consumer catch up, and counts lost and duplicated messages in the logs.</summary>
    public async Task<(long Lost, long Duplicated)> StopAsync()
    {
        await _stopProducer.CancelAsync();
        await _producer;
        var deadline = DateTime.UtcNow + TimeSpan.FromSeconds(30);
        while (Read < Acknowledged && DateTime.UtcNow < deadline && !_consumer.IsCompleted)
            await Task.Delay(5);
        await _stopConsumer.CancelAsync();
        await _consumer;

        // Every record stored in every partition log, sealed ones included.
        var stored = new Dictionary<(string, int), int>();
        foreach (var handle in topic.Handles)
        {
            if (handle.Log is not { } log)
                continue;
            for (var offset = log.LogStartOffset; offset < log.LogEndOffset;)
            {
                var read = log.Read(offset).Value;
                foreach (var record in read.Records)
                    stored[DemoMessages.Parse(record)] = stored.GetValueOrDefault(DemoMessages.Parse(record)) + 1;
                offset = read.NextOffset;
            }
        }

        var lost = _acknowledged.Keys.Count(k => !stored.ContainsKey(k)) + Math.Max(0, Acknowledged - Read);
        var duplicated = stored.Values.Sum(c => (long)c - 1) + Interlocked.Read(ref _readTwice);
        return (lost, duplicated);
    }

    public async ValueTask DisposeAsync()
    {
        await _stopProducer.CancelAsync();
        await _stopConsumer.CancelAsync();
        try
        {
            await Task.WhenAll(_producer, _consumer);
        }
        catch (Exception)
        {
            // Already reported by StopAsync.
        }

        _stopProducer.Dispose();
        _stopConsumer.Dispose();
    }
}

/// <summary>Scenario 1: a topic of 8 partitions as bars over the hash space, with message counts as 1,000 keys flow in.</summary>
internal sealed class HashRangesScenario(Narrator narrator, string directory)
{
    public int Rounds { get; init; } = 20;

    public async Task<HashRangesOutcome> RunAsync()
    {
        var n = narrator;
        n.Title("Topics and partitions: 8 hash ranges");
        await using var demo = await DemoBroker.StartAsync(directory);

        n.Step("Create the topic \"orders\" with 8 partitions");
        var topic = await demo.CreateTopicAsync("orders", 8);
        var view = new PartitionView(n, topic);
        n.Say("Each partition owns a contiguous range of the 64-bit key-hash space; together they tile it, no gaps, no overlaps.");
        n.Say($"A key goes to the partition whose range holds {n.Bold("xxHash64(key)")}.");
        n.Say($"Partition ids are UUIDv7, never reused: {n.Dim(topic.Layout.Active[0].Id.ToString())}");
        n.Say($"On disk, one log per partition: {n.Dim("data/messaging/orders/<partition-id>/")}");
        n.Panel(view.Lines());
        n.EndPanel();
        n.Pause(1500);

        n.Step($"Publish {N(Rounds)} rounds of 1,000 keys (key-0000 to key-0999)");
        for (var round = 0; round < Rounds; round++)
        {
            var batch = Enumerable.Range(0, 1000).Select(k => DemoMessages.Message(k, round)).ToList();
            var result = await demo.Broker.PublishAsync("orders", batch);
            if (result.IsFailure)
                throw new InvalidOperationException(result.Error.Message);
            n.Panel(view.Lines());
            n.Pause(120);
        }

        n.EndPanel();
        var counts = topic.Layout.Active.Select(p => topic.Handle(p.Id)!.Log!.LogEndOffset).ToList();
        n.Good($"{N(counts.Sum())} messages over {topic.Layout.Active.Count} partitions: from {N(counts.Min())} to {N(counts.Max())} each.");

        n.Step("Where some keys went");
        var eachKeyInRange = true;
        foreach (var key in new[] { 0, 1, 2, 42, 500, 999 })
        {
            var hash = KeyHash.Of(Encoding.UTF8.GetBytes(DemoMessages.Key(key)));
            var partition = topic.Map.Route(hash).Info;
            eachKeyInRange &= partition.Range.Contains(hash);
            n.Data($"{n.Cyan(DemoMessages.Key(key))}  xxHash64 {hash:X16}  ->  {view.Name(partition.Id)} [{PartitionView.Range(partition.Range)}]");
        }

        n.Say("The same key always hashes to the same partition, so its messages stay in order in one log.");
        n.Pause(1500);
        return new HashRangesOutcome(counts, 1000, HashRange.TileTheSpace(topic.Layout.Active.Select(p => p.Range)), eachKeyInRange);
    }
}

/// <summary>Scenarios 2 and 3: a live split from 8 to 16 partitions, and a merge back to 8, while a producer and a consumer run.</summary>
internal sealed class LiveRepartitionScenario(Narrator narrator, string directory, bool merge)
{
    /// <summary>Pause between batches of the producer. Keeps the live view readable; 0 publishes as fast as it can.</summary>
    public int BatchDelayMs { get; init; } = 2;

    /// <summary>How long traffic runs between steps, in milliseconds (scaled by the pace; at least this long with pace 0).</summary>
    public int TrafficMs { get; init; } = 1500;

    public async Task<LiveRepartitionOutcome> RunAsync()
    {
        var n = narrator;
        n.Title(merge ? "Live merge: 16 partitions back to 8, producer and consumer running" : "Live split: 8 partitions to 16, producer and consumer running");
        await using var demo = await DemoBroker.StartAsync(directory);
        var topic = await demo.CreateTopicAsync("orders", 8);
        var view = new PartitionView(n, topic);
        await using var traffic = new LiveTraffic(demo.Broker, topic, BatchDelayMs);

        n.Step("Start a producer and a consumer on the topic \"orders\" (8 partitions)");
        n.Say("The producer publishes batches of 100 messages over 1,000 keys; each key's sequence number counts up.");
        n.Say("The consumer reads with the lineage-aware reader and checks every key's sequence as it goes.");
        traffic.Start();
        await ShowTrafficAsync(view, traffic, TrafficMs);

        if (merge)
        {
            n.Step("Split all 8 partitions in two (as in the live split): 16 partitions");
            await SplitAllAsync(demo, topic, view, traffic, quiet: true);
            n.Panel(view.Lines(showSealed: false));
            n.EndPanel();
            await ShowTrafficAsync(view, traffic, TrafficMs / 2);

            n.Step("Merge each pair of adjacent children back into one, live");
            n.Say("A merge seals both parents at their exact end offsets; one child takes over the union of their ranges.");
            var pairs = topic.Layout.Active.Chunk(2).ToList();
            foreach (var pair in pairs)
            {
                var result = await demo.CommandAsync(c => c.HandleAsync(new MergePartitions("orders", pair[0].Id, pair[1].Id)));
                if (result.IsFailure)
                    throw new InvalidOperationException(result.Error.Message);
                n.Panel(view.Lines());
                await TrafficPauseAsync(view, traffic, 250);
            }
        }
        else
        {
            n.Step("Split each partition in two, one after another, while traffic flows");
            n.Say("A split seals the parent at its exact end offset: appends to it are refused from then on, and the producer");
            n.Say("routes them again to the child that now owns the key. The children start empty and record their parent.");
            await SplitAllAsync(demo, topic, view, traffic, quiet: false);
        }

        n.EndPanel();
        await ShowTrafficAsync(view, traffic, TrafficMs);
        var active = topic.Layout.Active.Count;
        n.Good($"{N(active)} active partitions tile the hash space; {N(topic.Layout.Partitions.Count(p => !p.IsActive))} sealed partitions keep their records until retention deletes them.");

        n.Step("The lineage");
        foreach (var line in view.LineageTree())
            n.Data(line);
        n.Pause(1500);

        n.Step("Stop the producer, let the consumer catch up, and check every message");
        var (lost, duplicated) = await traffic.StopAsync();
        n.Say($"Producer: {n.Bold(N(traffic.Acknowledged))} messages acknowledged; {N(topic.SealRetries)} publishes met a seal and were routed again.");
        n.Say($"Consumer: {n.Bold(N(traffic.Read))} messages read, parents always before their children.");
        Report(n, traffic.OutOfOrder, lost, duplicated);
        n.Pause(1500);

        return new LiveRepartitionOutcome(
            8, active, topic.Layout.Partitions.Count(p => !p.IsActive), HashRange.TileTheSpace(topic.Layout.Active.Select(p => p.Range)),
            traffic.Acknowledged, traffic.Read, traffic.OutOfOrder, lost, duplicated, topic.SealRetries);
    }

    private async Task SplitAllAsync(DemoBroker demo, TopicLog topic, PartitionView view, LiveTraffic traffic, bool quiet)
    {
        foreach (var parent in topic.Layout.Active.ToList())
        {
            var result = await demo.CommandAsync(c => c.HandleAsync(new SplitPartition("orders", parent.Id)));
            if (result.IsFailure)
                throw new InvalidOperationException(result.Error.Message);
            if (!quiet)
            {
                narrator.Panel(view.Lines());
                await TrafficPauseAsync(view, traffic, 250);
            }
        }
    }

    private async Task ShowTrafficAsync(PartitionView view, LiveTraffic traffic, int milliseconds)
    {
        var end = DateTime.UtcNow + TimeSpan.FromMilliseconds(Math.Max(50, milliseconds * Math.Min(narrator.Pace, 1)));
        do
        {
            narrator.Panel([.. view.Lines(), "", Counters(traffic)]);
            await Task.Delay(100);
        }
        while (DateTime.UtcNow < end);

        narrator.Panel([.. view.Lines(), "", Counters(traffic)]);
        narrator.EndPanel();
    }

    private async Task TrafficPauseAsync(PartitionView view, LiveTraffic traffic, int milliseconds)
    {
        var end = DateTime.UtcNow + TimeSpan.FromMilliseconds(Math.Max(20, milliseconds * Math.Min(narrator.Pace, 1)));
        do
        {
            narrator.Panel([.. view.Lines(), "", Counters(traffic)]);
            await Task.Delay(50);
        }
        while (DateTime.UtcNow < end);
    }

    private string Counters(LiveTraffic traffic) =>
        $"{narrator.Dim("produced")} {N(traffic.Acknowledged),9}   {narrator.Dim("consumed")} {N(traffic.Read),9}   {narrator.Dim("out of order")} {N(traffic.OutOfOrder)}";

    public static void Report(Narrator n, long outOfOrder, long lost, long duplicated)
    {
        void Check(long value, string what)
        {
            if (value == 0)
                n.Good($"{n.Bold("0")} {what}");
            else
                n.Bad($"{N(value)} {what}");
        }

        Check(outOfOrder, "out of order");
        Check(lost, "lost");
        Check(duplicated, "duplicated");
    }
}

/// <summary>Scenario 4: 100,000 messages over 1,000 keys and 8 partitions, read back and checked per key.</summary>
internal sealed class PerKeyOrderScenario(Narrator narrator, string directory)
{
    public int Messages { get; init; } = 100_000;

    public async Task<PerKeyOrderOutcome> RunAsync()
    {
        var n = narrator;
        n.Title("Per-key order: 100,000 messages, 1,000 keys, 8 partitions");
        await using var demo = await DemoBroker.StartAsync(directory);
        var topic = await demo.CreateTopicAsync("orders", 8, segmentBytes: 1024 * 1024);

        n.Step($"Publish {N(Messages)} messages: key-0000 to key-0999 in turn, each key's sequence number counting up");
        var batch = new List<AppendRecord>(1000);
        for (var i = 0; i < Messages; i++)
        {
            batch.Add(DemoMessages.Message(i % 1000, i / 1000));
            if (batch.Count == 1000 || i == Messages - 1)
            {
                var result = await demo.Broker.PublishAsync("orders", batch);
                if (result.IsFailure)
                    throw new InvalidOperationException(result.Error.Message);
                batch = new List<AppendRecord>(1000);
                n.Progress($"published {N(i + 1)}");
                n.Pause(15);
            }
        }

        n.EndProgress();
        var view = new PartitionView(n, topic);
        n.Panel(view.Lines());
        n.EndPanel();

        n.Step("Read everything back with the topic reader, across all 8 partitions");
        var reader = new TopicReader(topic, HashRange.Full);
        var next = new Dictionary<string, int>();
        var seen = new HashSet<(string, int)>();
        long read = 0, outOfOrder = 0, duplicated = 0;
        while (true)
        {
            var records = reader.Poll(10_000);
            if (records.Count == 0)
                break;
            foreach (var record in records)
            {
                var (key, sequence) = DemoMessages.Parse(record.Record);
                if (!seen.Add((key, sequence)))
                    duplicated++;
                if (sequence != next.GetValueOrDefault(key))
                    outOfOrder++;
                next[key] = sequence + 1;
            }

            read += records.Count;
            n.Progress($"read {N(read)}");
            n.Pause(15);
        }

        n.EndProgress();
        var lost = Messages - seen.Count;
        n.Say($"Read {n.Bold(N(read))} messages for {N(next.Count)} keys; each key's sequence must run 0, 1, 2, ... 99 with no gap or repeat.");
        LiveRepartitionScenario.Report(n, outOfOrder, lost, duplicated);
        n.Pause(1500);
        return new PerKeyOrderOutcome(Messages, next.Count, topic.Layout.Active.Count, read, outOfOrder, lost, duplicated);
    }
}
