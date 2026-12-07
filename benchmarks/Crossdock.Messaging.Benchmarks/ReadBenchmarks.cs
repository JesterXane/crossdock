using BenchmarkDotNet.Attributes;
using Crossdock.Messaging.Storage;

namespace Crossdock.Messaging.Benchmarks;

/// <summary>
/// Reads from a log of 1,000,000 records written in batches of 1, 10 or 100: a sequential read of 100,000 records from a
/// random start (1 MiB fetches, CRC32C checked, records decoded), and a one-batch read at a random offset (index lookup
/// and short scan).
/// </summary>
[MemoryDiagnoser]
[Config(typeof(ThroughputConfig))]
public class ReadBenchmarks
{
    private const int LogRecords = 1_000_000;
    private readonly Random _random = new(156);
    private string _directory = "";
    private PartitionLog _log = null!;

    [Params(1, 10, 100)]
    public int BatchSize { get; set; }

    [GlobalSetup]
    public void Setup()
    {
        _directory = BenchmarkLogs.NewDirectory();
        _log = PartitionLog.Open(_directory, BenchmarkLogs.Config(), TimeProvider.System);
        var batches = BenchmarkLogs.Batches(BatchSize, BenchmarkLogs.RecordsPerOperation);
        for (var written = 0; written < LogRecords; written += BenchmarkLogs.RecordsPerOperation)
        {
            foreach (var batch in batches)
                _log.Append(batch);
        }
    }

    [GlobalCleanup]
    public void Cleanup()
    {
        _log.Dispose();
        BenchmarkLogs.Delete(_directory);
    }

    [Benchmark]
    public long Read100kRecords()
    {
        var offset = _random.NextInt64(0, LogRecords - BenchmarkLogs.RecordsPerOperation);
        var end = offset + BenchmarkLogs.RecordsPerOperation;
        while (offset < end)
            offset = _log.Read(offset, 1024 * 1024).Value.NextOffset;
        return offset;
    }

    [Benchmark]
    public int RandomOffsetRead() => _log.Read(_random.NextInt64(0, LogRecords), 1).Value.Records.Count;
}
