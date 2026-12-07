using BenchmarkDotNet.Attributes;
using Crossdock.Messaging.Storage;

namespace Crossdock.Messaging.Benchmarks;

/// <summary>
/// Cleaning throughput: one compaction run over 100,000 records (10 versions of 10,000 keys, batches of 10, 4 MiB segments),
/// with the default 128 MiB offset map (one pass) and with a 256 KiB map (about 5,900 keys a pass, so many passes).
/// Each iteration compacts a freshly written log.
/// </summary>
[MemoryDiagnoser]
[Config(typeof(ThroughputConfig))]
[InvocationCount(1)] // each iteration compacts the log its setup wrote, once
public class CompactionBenchmarks
{
    private const int Keys = 10_000;
    private const int BatchSize = 10;

    private static readonly LogConfig Config = new()
    {
        SegmentBytes = 4 * 1024 * 1024,
        CleanupPolicy = CleanupPolicy.Compact,
        MinCleanableDirtyRatio = 0,
    };

    private AppendRecord[][] _batches = [];
    private OffsetMap _map = null!;
    private string _directory = "";
    private PartitionLog _log = null!;

    [Params(128L * 1024 * 1024, 256L * 1024)]
    public long OffsetMapBytes { get; set; }

    [GlobalSetup]
    public void Setup()
    {
        _map = new OffsetMap(OffsetMapBytes);
        var random = new Random(156);
        _batches = new AppendRecord[BenchmarkLogs.RecordsPerOperation / BatchSize][];
        for (var b = 0; b < _batches.Length; b++)
        {
            _batches[b] = new AppendRecord[BatchSize];
            for (var r = 0; r < BatchSize; r++)
            {
                var key = BitConverter.GetBytes((long)((b * BatchSize + r) % Keys)); // 8 bytes
                var value = new byte[BenchmarkLogs.ValueBytes];
                random.NextBytes(value);
                _batches[b][r] = new AppendRecord(key, value);
            }
        }
    }

    [IterationSetup]
    public void WriteLog()
    {
        _directory = BenchmarkLogs.NewDirectory();
        _log = PartitionLog.Open(_directory, Config, TimeProvider.System);
        foreach (var batch in _batches)
            _log.Append(batch);
        _log.Roll();
    }

    [IterationCleanup]
    public void DeleteLog()
    {
        _log.Dispose();
        BenchmarkLogs.Delete(_directory);
    }

    [Benchmark]
    public int Compact100kRecords() => _log.Compact(_map).Passes;
}
