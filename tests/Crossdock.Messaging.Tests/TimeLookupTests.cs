using Crossdock.Messaging.Storage;
using static Crossdock.Messaging.Tests.TestRecords;

namespace Crossdock.Messaging.Tests;

/// <summary>
/// MSG 6: a rewind to a time finds its start through the per-segment time index (MSG 1), in a closed segment and in the
/// active one, and the lookup's work is counted (as MSG 1's read diagnostics are) to prove it is an index lookup, not a scan.
/// </summary>
public sealed class TimeLookupTests : IDisposable
{
    private const long Base = 1_000_000;
    private const int IndexInterval = 256;
    private readonly TempDirectory _dir = new();

    public void Dispose() => _dir.Dispose();

    /// <summary>Records 0..count-1, one per batch, stamped Base + 10 ms each.</summary>
    private static PartitionLog Filled(string path, int count)
    {
        var log = PartitionLog.Open(path, TestConfigs.Small(segmentBytes: 32 * 1024, indexIntervalBytes: IndexInterval), TimeProvider.System);
        for (var i = 0; i < count; i++)
            Assert.True(log.Append([Numbered(i, timestamp: Base + (i * 10))]).IsSuccess);
        return log;
    }

    [Fact]
    public void A_lookup_in_a_closed_segment_searches_one_segment_through_its_time_and_offset_indexes()
    {
        using var log = Filled(_dir.Path, 6_000);
        Assert.True(log.Segments.Count > 5);
        var random = new Random(161);

        for (var i = 0; i < 300; i++)
        {
            var target = random.Next(0, 5_000); // in a closed segment
            var found = log.FindOffsetByTimestamp(Base + (target * 10) - 3, out var work);

            Assert.Equal(target, found);
            Assert.Equal(1, work.SegmentsSearched);
            Assert.Equal(1, work.TimeIndexLookups);
            Assert.Equal(1, work.OffsetIndexLookups);
            // From the index entry before the target: at most one index interval of batches, plus the target's batch.
            Assert.True(work.BytesScanned <= IndexInterval + 256, $"target {target}: scanned {work.BytesScanned} bytes in {work.BatchesScanned} batches");
        }
    }

    [Fact]
    public void A_lookup_in_the_active_segment_uses_its_index_too()
    {
        using var log = Filled(_dir.Path, 6_000);
        var active = log.ActiveSegment;
        Assert.True(active.TimeIndexEntryCount > 2, "the active segment needs a few time index entries for this test");
        var first = active.BaseOffset;
        var last = log.LogEndOffset - 1;

        foreach (var target in new[] { first, first + ((last - first) / 2), last })
        {
            var found = log.FindOffsetByTimestamp(Base + (target * 10), out var work);

            Assert.Equal(target, found);
            Assert.Equal(1, work.SegmentsSearched);
            Assert.Equal(log.Segments.Count - 1, work.SegmentsSkipped);
            Assert.True(work.BytesScanned <= IndexInterval + 256, $"target {target}: scanned {work.BytesScanned} bytes");
        }
    }

    [Fact]
    public void A_time_after_every_record_finds_nothing_and_touches_no_segment_file()
    {
        using var log = Filled(_dir.Path, 3_000);

        Assert.Null(log.FindOffsetByTimestamp(Base + 30_000, out var work));
        Assert.Equal(0, work.SegmentsSearched);
        Assert.Equal(0, work.BytesScanned);
        Assert.Equal(log.Segments.Count, work.SegmentsSkipped);
    }

    [Fact]
    public void The_work_does_not_grow_with_the_log()
    {
        using var small = Filled(_dir.Sub("small"), 2_000);
        using var large = Filled(_dir.Sub("large"), 20_000);

        small.FindOffsetByTimestamp(Base + (1_000 * 10), out var smallWork);
        large.FindOffsetByTimestamp(Base + (10_000 * 10), out var largeWork);

        Assert.Equal(1, smallWork.SegmentsSearched);
        Assert.Equal(1, largeWork.SegmentsSearched);
        Assert.True(largeWork.BytesScanned <= IndexInterval + 256);
        Assert.True(smallWork.BytesScanned <= IndexInterval + 256);
    }

    [Fact]
    public void A_record_stamped_before_an_earlier_one_does_not_hide_the_first_record_at_or_after_the_time()
    {
        using var log = PartitionLog.Open(_dir.Path, TestConfigs.Small(segmentBytes: 32 * 1024, indexIntervalBytes: IndexInterval), TimeProvider.System);
        long[] stamps = [100, 200, 300, 150, 400, 120, 500]; // offsets 3 and 5 are stragglers stamped before offset 2
        foreach (var (stamp, i) in stamps.Select((s, i) => (s, i)))
            Assert.True(log.Append([Numbered(i, timestamp: Base + stamp)]).IsSuccess);

        Assert.Equal(2, log.FindOffsetByTimestamp(Base + 250));
        Assert.Equal(1, log.FindOffsetByTimestamp(Base + 140));
        Assert.Equal(4, log.FindOffsetByTimestamp(Base + 301));
    }
}
