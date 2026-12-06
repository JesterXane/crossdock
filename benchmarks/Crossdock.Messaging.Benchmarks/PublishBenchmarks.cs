using BenchmarkDotNet.Attributes;
using Crossdock.Messaging.Broker;
using Crossdock.Messaging.Storage;

namespace Crossdock.Messaging.Benchmarks;

/// <summary>
/// Publish throughput through the broker: 100,000 records (8-byte key, 100-byte value) per operation, published 100 at a
/// time into a fresh topic of 1, 8 or 16 partitions. Keyed records are routed by the xxHash64 of their key; keyless ones by
/// the sticky partitioner. Records/s and MB/s are in the extra columns.
/// </summary>
[MemoryDiagnoser]
[Config(typeof(ThroughputConfig))]
public class PublishBenchmarks
{
    private AppendRecord[][] _batches = [];
    private BenchmarkBroker _broker = null!;
    private TopicLog _topic = null!;
    private int _iteration;

    [Params(1, 8, 16)]
    public int Partitions { get; set; }

    [Params(true, false)]
    public bool Keyed { get; set; }

    [GlobalSetup]
    public void Setup()
    {
        var batches = BenchmarkLogs.Batches(100, BenchmarkLogs.RecordsPerOperation);
        _batches = Keyed ? batches : [.. batches.Select(b => b.Select(r => r with { Key = null }).ToArray())];
        _broker = BenchmarkBroker.StartAsync().GetAwaiter().GetResult();
    }

    [IterationSetup]
    public void CreateTopic() => _topic = _broker.CreateTopicAsync($"publish-{_iteration++}", Partitions).GetAwaiter().GetResult();

    [Benchmark]
    public async Task<long> Publish100kRecords()
    {
        long last = 0;
        foreach (var batch in _batches)
        {
            var result = await _topic.PublishAsync(batch);
            last = result.Value.Positions[^1].Offset;
        }

        return last;
    }

    [GlobalCleanup]
    public void Cleanup() => _broker.DisposeAsync().AsTask().GetAwaiter().GetResult();
}
