using BenchmarkDotNet.Attributes;
using Crossdock.Messaging.Storage;

namespace Crossdock.Messaging.Benchmarks;

/// <summary>
/// Append throughput: 100,000 records (8-byte key, 100-byte value) per operation, in batches of 1, 10 or 100, into a
/// fresh log each iteration. Fsync is left to the OS (the default). Records/s and MB/s are in the extra columns.
/// </summary>
[MemoryDiagnoser]
[Config(typeof(ThroughputConfig))]
public class AppendBenchmarks
{
    private AppendRecord[][] _batches = [];
    private string _directory = "";
    private PartitionLog _log = null!;

    [Params(1, 10, 100)]
    public int BatchSize { get; set; }

    [GlobalSetup]
    public void Setup() => _batches = BenchmarkLogs.Batches(BatchSize, BenchmarkLogs.RecordsPerOperation);

    [IterationSetup]
    public void OpenLog()
    {
        _directory = BenchmarkLogs.NewDirectory();
        _log = PartitionLog.Open(_directory, BenchmarkLogs.Config(), TimeProvider.System);
    }

    [IterationCleanup]
    public void DeleteLog()
    {
        _log.Dispose();
        BenchmarkLogs.Delete(_directory);
    }

    [Benchmark]
    public long Append100kRecords()
    {
        foreach (var batch in _batches)
            _log.Append(batch);
        return _log.LogEndOffset;
    }
}
