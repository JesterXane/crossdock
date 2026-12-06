using System.Text;
using Crossdock.Messaging.Storage;

namespace Crossdock.Messaging.Tests;

/// <summary>A fresh temporary directory, deleted afterwards (best effort).</summary>
internal sealed class TempDirectory : IDisposable
{
    public TempDirectory()
        : this(System.IO.Path.Combine(System.IO.Path.GetTempPath(), $"crossdock-msg-test-{Guid.NewGuid():N}"))
    {
    }

    /// <summary>A given directory (created if missing), for example one a parent test process owns.</summary>
    public TempDirectory(string path)
    {
        Path = path;
        System.IO.Directory.CreateDirectory(Path);
    }

    public string Path { get; }

    public string Sub(string name) => System.IO.Path.Combine(Path, name);

    public void Dispose()
    {
        for (var attempt = 0; attempt < 5; attempt++)
        {
            try
            {
                if (System.IO.Directory.Exists(Path))
                    System.IO.Directory.Delete(Path, recursive: true);
                return;
            }
            catch (Exception e) when (e is IOException or UnauthorizedAccessException)
            {
                GC.Collect();
                GC.WaitForPendingFinalizers();
                Thread.Sleep(50);
            }
        }
    }
}

/// <summary>A clock the test moves by hand.</summary>
internal sealed class ManualTimeProvider(DateTimeOffset start) : TimeProvider
{
    private DateTimeOffset _now = start;

    public ManualTimeProvider()
        : this(new DateTimeOffset(2026, 12, 1, 0, 0, 0, TimeSpan.Zero))
    {
    }

    public long NowMs => _now.ToUnixTimeMilliseconds();

    public override DateTimeOffset GetUtcNow() => _now;

    public void Advance(TimeSpan by) => _now += by;
}

internal static class TestRecords
{
    public static byte[] Bytes(string text) => Encoding.UTF8.GetBytes(text);

    public static string Text(byte[]? bytes) => bytes is null ? "<null>" : Encoding.UTF8.GetString(bytes);

    /// <summary>A deterministic record for offset <paramref name="i"/>: key "k{i}", a value of 20 to 83 bytes.</summary>
    public static AppendRecord Numbered(long i, long? timestamp = null) => new(Bytes($"k{i}"), Value(i), timestamp);

    public static byte[] Value(long i)
    {
        var length = 20 + (int)(i % 64);
        var value = new byte[length];
        for (var b = 0; b < length; b++)
            value[b] = (byte)(i * 31 + b);
        return value;
    }

    public static List<AppendRecord> Range(long from, int count, long? timestamp = null) =>
        Enumerable.Range(0, count).Select(i => Numbered(from + i, timestamp)).ToList();

    /// <summary>Appends <paramref name="count"/> numbered records in batches of <paramref name="batchSize"/>.</summary>
    public static void AppendNumbered(PartitionLog log, int count, int batchSize = 10, long? timestamp = null)
    {
        var next = log.LogEndOffset;
        var end = next + count;
        while (next < end)
        {
            var n = (int)Math.Min(batchSize, end - next);
            var result = log.Append(Range(next, n, timestamp));
            Assert.True(result.IsSuccess, result.ToString());
            next += n;
        }
    }

    /// <summary>Every record in the log from <paramref name="from"/>, read in chunks.</summary>
    public static List<LogRecord> ReadAll(PartitionLog log, long from = -1, int maxBytes = 64 * 1024)
    {
        var records = new List<LogRecord>();
        var offset = from < 0 ? log.LogStartOffset : from;
        while (offset < log.LogEndOffset)
        {
            var result = log.Read(offset, maxBytes);
            Assert.True(result.IsSuccess, result.ToString());
            records.AddRange(result.Value.Records);
            Assert.True(result.Value.NextOffset > offset, "a read must make progress");
            offset = result.Value.NextOffset;
        }

        return records;
    }

    /// <summary>Asserts the records are exactly the numbered records from..to-1, in order.</summary>
    public static void AssertNumbered(IReadOnlyList<LogRecord> records, long from, long to)
    {
        Assert.Equal(to - from, records.Count);
        for (var i = 0; i < records.Count; i++)
        {
            var expected = from + i;
            var record = records[i];
            if (record.Offset != expected || Text(record.Key) != $"k{expected}" || !record.Value!.AsSpan().SequenceEqual(Value(expected)))
                Assert.Fail($"Record {i} is offset {record.Offset} key {Text(record.Key)}; expected offset {expected}.");
        }
    }
}

internal static class TestConfigs
{
    /// <summary>Small segments, so tests roll, index and recover quickly.</summary>
    public static LogConfig Small(int segmentBytes = 64 * 1024, int indexIntervalBytes = 1024) => new()
    {
        SegmentBytes = segmentBytes,
        IndexIntervalBytes = indexIntervalBytes,
    };
}

internal static class TopicCommandExtensions
{
    /// <summary>CreateTopic, for tests that only need a name and a configuration.</summary>
    public static Task<Crossdock.Contracts.Result<Topics.TopicDefinition, Topics.TopicError>> CreateAsync(
        this Topics.TopicCommands commands, string name, LogConfig? config = null, int partitions = 1) =>
        commands.HandleAsync(new Topics.CreateTopic(name, config, partitions));
}
