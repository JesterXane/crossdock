using System.Globalization;
using Crossdock.Infrastructure.Keys;

namespace Crossdock.Tests.Types;

/// <summary>
/// Server-side UUIDv7 values (CrossDB's <c>UuidV7Generator</c>, written to
/// <c>crossdb/crates/crossdb-types/tests/data/uuidv7.txt</c> by <c>tests/uuid_vectors.rs</c>) sort the same as
/// <see cref="UuidV7.New(TimeProvider)"/> values from .NET (JAM-750). Both put a 48-bit big-endian Unix millisecond
/// timestamp in the most significant bits (RFC 9562, section 5.7,
/// <see href="https://www.rfc-editor.org/rfc/rfc9562#section-5.7"/>); CrossDB fills the 12-bit <c>rand_a</c> with a
/// counter that increases within a millisecond (section 6.2, method 1, "Fixed Bit-Length Dedicated Counter"). row-key/1
/// orders UUIDs by their 16 bytes in RFC 9562 order, which <see cref="Guid.ToByteArray(bool)"/> with <c>bigEndian: true</c>
/// returns (<see href="https://learn.microsoft.com/en-us/dotnet/api/system.guid.tobytearray"/>).
/// </summary>
public class CrossDbUuidV7Tests
{
    private const string VectorFile = "crossdb/crates/crossdb-types/tests/data/uuidv7.txt";

    private sealed class FixedTimeProvider(DateTimeOffset now) : TimeProvider
    {
        public override DateTimeOffset GetUtcNow() => now;
    }

    private static string RepositoryRoot()
    {
        for (DirectoryInfo? dir = new(AppContext.BaseDirectory); dir is not null; dir = dir.Parent)
        {
            if (File.Exists(Path.Combine(dir.FullName, "Crossdock.slnx")))
            {
                return dir.FullName;
            }
        }

        throw new InvalidOperationException("Crossdock.slnx not found above " + AppContext.BaseDirectory);
    }

    private static List<(long ReportedMillis, Guid Id)> RustValues()
    {
        var values = new List<(long, Guid)>();
        foreach (string line in File.ReadAllLines(Path.Combine(RepositoryRoot(), VectorFile)))
        {
            if (line.Length == 0 || line.StartsWith('#'))
            {
                continue;
            }

            string[] parts = line.Split(' ');
            Assert.Equal(2, parts.Length);
            values.Add((long.Parse(parts[0], CultureInfo.InvariantCulture), Guid.Parse(parts[1])));
        }

        return values;
    }

    /// <summary>The 48-bit unix_ts_ms field: the first 6 bytes in RFC 9562 order.</summary>
    private static long TimestampMillis(Guid id)
    {
        byte[] bytes = id.ToByteArray(bigEndian: true);
        long millis = 0;
        for (int i = 0; i < 6; i++)
        {
            millis = (millis << 8) | bytes[i];
        }

        return millis;
    }

    [Fact]
    public void Rust_UUIDv7_values_are_version_7_and_keep_the_clock_unless_it_went_back()
    {
        List<(long ReportedMillis, Guid Id)> values = RustValues();
        Assert.True(values.Count >= 10);
        foreach ((long reported, Guid id) in values)
        {
            Assert.Equal(7, id.Version);
            Assert.True(UuidV7.IsVersion7(id));
            Assert.Equal(id.ToString("D", CultureInfo.InvariantCulture), id.ToString());
            Assert.True(TimestampMillis(id) >= reported);
        }

        // The file covers a clock that went back: some value's timestamp is later than its clock reading.
        Assert.Contains(values, v => TimestampMillis(v.Id) > v.ReportedMillis);
    }

    [Fact]
    public void Rust_and_dotnet_UUIDv7_values_sort_by_their_bytes_in_timestamp_order()
    {
        List<(long ReportedMillis, Guid Id)> rust = RustValues();

        // For each Rust value with timestamp T, one .NET value at T − 1 ms and one at T + 1 ms. Each value is keyed by
        // (timestamp ms, rank): .NET values have rank 0, Rust values 1000 + their generation order.
        var expected = new List<(long Millis, int Rank, Guid Id)>();
        for (int i = 0; i < rust.Count; i++)
        {
            long t = TimestampMillis(rust[i].Id);
            expected.Add((t, 1_000 + i, rust[i].Id));
            foreach (long dotnetMillis in new[] { t - 1, t + 1 })
            {
                Guid id = UuidV7.New(new FixedTimeProvider(DateTimeOffset.FromUnixTimeMilliseconds(dotnetMillis)));
                Assert.Equal(dotnetMillis, TimestampMillis(id));
                expected.Add((dotnetMillis, 0, id));
            }
        }

        // Within one millisecond, .NET's random rand_a is unordered relative to Rust's counter, so the check is per
        // millisecond: every value of an earlier millisecond sorts before every value of a later one, and Rust's values
        // of one millisecond keep their order.
        Guid[] sorted = expected.Select(e => e.Id).ToArray();
        Array.Sort(sorted, (a, b) => a.ToByteArray(bigEndian: true).AsSpan().SequenceCompareTo(b.ToByteArray(bigEndian: true)));
        Dictionary<Guid, (long Millis, int Rank)> keyOf = expected.ToDictionary(e => e.Id, e => (e.Millis, e.Rank));
        for (int i = 1; i < sorted.Length; i++)
        {
            (long Millis, int Rank) previous = keyOf[sorted[i - 1]];
            (long Millis, int Rank) current = keyOf[sorted[i]];
            Assert.True(previous.Millis <= current.Millis, $"{sorted[i - 1]} ({previous.Millis}) sorts before {sorted[i]} ({current.Millis})");
            if (previous.Millis == current.Millis && previous.Rank >= 1_000 && current.Rank >= 1_000)
            {
                Assert.True(previous.Rank < current.Rank, $"Rust values {sorted[i - 1]} and {sorted[i]} are out of generation order");
            }
        }

        // Every .NET T − 1 value sorts before the Rust value of T, and every T + 1 value after it.
        int Position(Guid id) => Array.IndexOf(sorted, id);
        foreach (var rustValue in expected.Where(e => e.Rank >= 1_000))
        {
            foreach (var dotnetValue in expected.Where(e => e.Rank == 0))
            {
                if (dotnetValue.Millis < rustValue.Millis)
                {
                    Assert.True(Position(dotnetValue.Id) < Position(rustValue.Id));
                }
                else if (dotnetValue.Millis > rustValue.Millis)
                {
                    Assert.True(Position(dotnetValue.Id) > Position(rustValue.Id));
                }
            }
        }
    }
}
