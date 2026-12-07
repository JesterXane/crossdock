using BenchmarkDotNet.Attributes;
using Crossdock.Messaging.Storage;

namespace Crossdock.Messaging.Benchmarks;

/// <summary>
/// MSG 6: the lookup a rewind to a time makes, against the size of the log. Records are stamped 1 ms apart in batches of 10,
/// in 16 MiB segments (so the larger logs span many segments); each operation finds the first offset at or after a random
/// time. An index lookup stays flat as the log grows; a scan would grow with it.
/// </summary>
[MemoryDiagnoser]
public class TimeLookupBenchmarks
{
    private const long Base = 1_700_000_000_000;
    private readonly Random _random = new(161);
    private string _directory = "";
    private PartitionLog _log = null!;

    [Params(10_000, 100_000, 1_000_000)]
    public int LogRecords { get; set; }

    [GlobalSetup]
    public void Setup()
    {
        _directory = BenchmarkLogs.NewDirectory();
        _log = PartitionLog.Open(_directory, BenchmarkLogs.Config() with { SegmentBytes = 16 * 1024 * 1024 }, TimeProvider.System);
        var value = new byte[BenchmarkLogs.ValueBytes];
        for (var offset = 0; offset < LogRecords; offset += 10)
        {
            var batch = new AppendRecord[10];
            for (var i = 0; i < batch.Length; i++)
                batch[i] = new AppendRecord(BitConverter.GetBytes(offset + i), value, Base + offset + i);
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
    public long? FindOffsetByTimestamp() => _log.FindOffsetByTimestamp(Base + _random.NextInt64(0, LogRecords));
}
