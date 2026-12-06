using Crossdock.Messaging.Storage;

namespace Crossdock.Messaging.Benchmarks;

/// <summary>Shared setup: record shapes, log configuration and temporary directories.</summary>
internal static class BenchmarkLogs
{
    /// <summary>Records per throughput operation, so every batch size moves the same data.</summary>
    public const int RecordsPerOperation = 100_000;

    public const int KeyBytes = 8;
    public const int ValueBytes = 100;

    /// <summary>Large segments (rolls are rare, as in production) but not the 1 GiB default, to keep disk use modest.</summary>
    public static LogConfig Config(FsyncPolicy? fsync = null) => new()
    {
        SegmentBytes = 256 * 1024 * 1024,
        FsyncPolicy = fsync ?? FsyncPolicy.OperatingSystem,
    };

    public static string NewDirectory() => Path.Combine(Path.GetTempPath(), $"crossdock-msg-bench-{Guid.NewGuid():N}");

    public static void Delete(string directory)
    {
        try
        {
            if (Directory.Exists(directory))
                Directory.Delete(directory, recursive: true);
        }
        catch (IOException)
        {
            // Best effort: the directory is in the temp folder.
        }
    }

    /// <summary>Batches of <paramref name="batchSize"/> records with 8-byte keys and 100-byte values, reused for every append.</summary>
    public static AppendRecord[][] Batches(int batchSize, int records)
    {
        var random = new Random(156);
        var batches = new AppendRecord[records / batchSize][];
        for (var b = 0; b < batches.Length; b++)
        {
            batches[b] = new AppendRecord[batchSize];
            for (var r = 0; r < batchSize; r++)
            {
                var key = new byte[KeyBytes];
                var value = new byte[ValueBytes];
                random.NextBytes(key);
                random.NextBytes(value);
                batches[b][r] = new AppendRecord(key, value);
            }
        }

        return batches;
    }
}
