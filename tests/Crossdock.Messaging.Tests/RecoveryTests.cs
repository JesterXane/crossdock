using Crossdock.Messaging.Storage;
using static Crossdock.Messaging.Tests.TestRecords;

namespace Crossdock.Messaging.Tests;

/// <summary>
/// Crash recovery inside one process: <see cref="PartitionLog.Abandon"/> lets go of the files the way a killed process
/// does (no flush, no sealing, no clean-shutdown marker), then the files are damaged on purpose and the log is reopened.
/// </summary>
public sealed class RecoveryTests : IDisposable
{
    private static readonly LogConfig Config = TestConfigs.Small(segmentBytes: 16 * 1024, indexIntervalBytes: 256);
    private readonly TempDirectory _dir = new();

    public void Dispose() => _dir.Dispose();

    [Fact]
    public void After_a_crash_every_appended_record_is_recovered_from_the_page_cache()
    {
        var log = PartitionLog.Open(_dir.Path, Config, TimeProvider.System);
        AppendNumbered(log, 777, batchSize: 7);
        log.Abandon();

        using var reopened = PartitionLog.Open(_dir.Path, Config, TimeProvider.System);
        Assert.False(reopened.Recovery.CleanShutdown);
        Assert.Null(reopened.Recovery.ActiveStop);
        Assert.Equal(0, reopened.Recovery.ScannedFromPosition); // no marker: full recovery of the active segment
        Assert.Equal(777, reopened.LogEndOffset);
        AssertNumbered(ReadAll(reopened), 0, 777);
    }

    [Fact]
    public void A_torn_batch_at_the_end_is_truncated_and_zeroed_and_appends_continue_from_there()
    {
        var log = PartitionLog.Open(_dir.Path, Config, TimeProvider.System);
        AppendNumbered(log, 50, batchSize: 5);
        var active = log.ActiveSegment;
        var end = active.Size;
        var path = active.LogPath;
        log.Abandon();

        // Half of a copy of the first batch, written where the next batch would go: what a kill mid-copy leaves behind.
        var firstBatch = ReadFile(path, 0, 200);
        WriteFile(path, end, firstBatch.AsSpan(0, 100));

        using (var reopened = PartitionLog.Open(_dir.Path, Config, TimeProvider.System))
        {
            Assert.Equal(50, reopened.LogEndOffset);
            Assert.NotNull(reopened.Recovery.ActiveStop);
            Assert.True(reopened.Recovery.TruncatedBytes > 0);
            AppendNumbered(reopened, 10, batchSize: 5);
        }

        Assert.True(ReadFile(path, 0, (int)new FileInfo(path).Length).AsSpan(Config.SegmentBytes / 2).IndexOfAnyExcept((byte)0) < 0);
        using var again = PartitionLog.Open(_dir.Path, Config, TimeProvider.System);
        AssertNumbered(ReadAll(again), 0, 60);
    }

    [Fact]
    public void After_a_clean_close_a_torn_batch_written_past_the_end_is_truncated_and_every_record_reads_back()
    {
        // The path the demo's crash scenario took on Linux CI when its writer finished before the kill: the log was closed
        // cleanly (marker written, indexes sealed), then half a batch was written after its end.
        var log = PartitionLog.Open(_dir.Path, Config, TimeProvider.System);
        AppendNumbered(log, 50, batchSize: 5);
        var end = log.ActiveSegment.Size;
        var path = log.ActiveSegment.LogPath;
        log.Dispose();
        var firstBatch = ReadFile(path, 0, 200);
        WriteFile(path, end, firstBatch.AsSpan(0, 100));

        using (var reopened = PartitionLog.Open(_dir.Path, Config, TimeProvider.System))
        {
            Assert.True(reopened.Recovery.CleanShutdown);
            Assert.NotNull(reopened.Recovery.ActiveStop);
            Assert.Equal(100, reopened.Recovery.TruncatedBytes);
            Assert.Equal(50, reopened.LogEndOffset);
            AssertNumbered(ReadAll(reopened), 0, 50);
            AppendNumbered(reopened, 10, batchSize: 5);
        }

        using var again = PartitionLog.Open(_dir.Path, Config, TimeProvider.System);
        AssertNumbered(ReadAll(again), 0, 60);
    }

    [Fact]
    public void A_corrupt_batch_in_the_active_segment_and_everything_after_it_are_truncated()
    {
        var log = PartitionLog.Open(_dir.Path, Config, TimeProvider.System);
        AppendNumbered(log, 40, batchSize: 10); // 4 batches, all in the active segment
        var positions = BatchPositions(log.ActiveSegment);
        var path = log.ActiveSegment.LogPath;
        log.Abandon();

        FlipByte(path, positions[2] + 70); // inside the third batch's records: its CRC32C no longer matches

        using var reopened = PartitionLog.Open(_dir.Path, Config, TimeProvider.System);
        Assert.Equal("BadCrc", reopened.Recovery.ActiveStop);
        Assert.Equal(20, reopened.LogEndOffset);
        AssertNumbered(ReadAll(reopened), 0, 20);
    }

    [Fact]
    public void A_stale_but_valid_batch_after_the_end_is_not_accepted_because_its_offset_is_out_of_order()
    {
        var log = PartitionLog.Open(_dir.Path, Config, TimeProvider.System);
        AppendNumbered(log, 30, batchSize: 10);
        var end = log.ActiveSegment.Size;
        var path = log.ActiveSegment.LogPath;
        log.Abandon();

        var firstBatchLength = BatchPositions(path, end)[1];
        WriteFile(path, end, ReadFile(path, 0, firstBatchLength)); // a complete, valid batch with offsets 0..9

        using var reopened = PartitionLog.Open(_dir.Path, Config, TimeProvider.System);
        Assert.Equal(30, reopened.LogEndOffset);
        Assert.Equal("offset out of order", reopened.Recovery.ActiveStop);
        AssertNumbered(ReadAll(reopened), 0, 30);
    }

    [Fact]
    public void A_corrupt_byte_in_a_closed_segment_fails_the_read_that_reaches_it_and_nothing_else()
    {
        var log = PartitionLog.Open(_dir.Path, Config, TimeProvider.System);
        AppendNumbered(log, 1000, batchSize: 10);
        var closed = log.Segments[0];
        var positions = BatchPositions(closed);
        var victimOffset = closed.BaseOffset + 10 * (positions.Count - 2); // the second-to-last batch
        var path = closed.LogPath;
        log.Dispose();

        FlipByte(path, positions[^2] + 80);

        using var reopened = PartitionLog.Open(_dir.Path, Config, TimeProvider.System);
        Assert.Throws<LogCorruptionException>(() => reopened.Read(victimOffset));
        AssertNumbered(reopened.Read(0, maxBytes: 1).Value.Records, 0, 10);
        Assert.True(reopened.Read(closed.NextOffset).IsSuccess);
    }

    [Theory]
    [InlineData(true)]
    [InlineData(false)]
    public void A_deleted_index_of_a_closed_segment_is_rebuilt_identically(bool cleanShutdown)
    {
        var log = PartitionLog.Open(_dir.Path, Config, TimeProvider.System);
        AppendNumbered(log, 1000, batchSize: 3);
        var closed = log.Segments[1];
        var index = File.ReadAllBytes(closed.IndexPath);
        var timeIndex = File.ReadAllBytes(closed.TimeIndexPath);
        Close(log, cleanShutdown);

        File.Delete(closed.IndexPath);

        using var reopened = PartitionLog.Open(_dir.Path, Config, TimeProvider.System);
        Assert.Contains(closed.BaseOffset, reopened.Recovery.RebuiltIndexes);
        Assert.Equal(index, File.ReadAllBytes(closed.IndexPath));
        Assert.Equal(timeIndex, File.ReadAllBytes(closed.TimeIndexPath));
        AssertIndexedRead(reopened, closed.BaseOffset + 100);
        AssertNumbered(ReadAll(reopened), 0, 1000);
    }

    [Theory]
    [InlineData("flip an entry")]
    [InlineData("cut the file short")]
    [InlineData("wrong segment length")]
    public void A_closed_index_with_a_bad_checksum_or_length_is_rebuilt(string damage)
    {
        var log = PartitionLog.Open(_dir.Path, Config, TimeProvider.System);
        AppendNumbered(log, 1000, batchSize: 3);
        var closed = log.Segments[0];
        var index = File.ReadAllBytes(closed.IndexPath);
        log.Dispose();

        switch (damage)
        {
            case "flip an entry":
                FlipByte(closed.IndexPath, IndexFile.HeaderSize + 5);
                break;
            case "cut the file short":
                using (var stream = new FileStream(closed.IndexPath, FileMode.Open))
                    stream.SetLength(stream.Length - 3);
                break;
            default:
                FlipByte(closed.IndexPath, 23); // a byte of the header's segment length
                break;
        }

        using var reopened = PartitionLog.Open(_dir.Path, Config, TimeProvider.System);
        Assert.Contains(closed.BaseOffset, reopened.Recovery.RebuiltIndexes);
        Assert.Equal(index, File.ReadAllBytes(closed.IndexPath));
        AssertNumbered(ReadAll(reopened), 0, 1000);
    }

    [Theory]
    [InlineData(true)]
    [InlineData(false)]
    public void A_deleted_index_of_the_active_segment_is_rebuilt_from_the_segment(bool cleanShutdown)
    {
        var log = PartitionLog.Open(_dir.Path, Config, TimeProvider.System);
        AppendNumbered(log, 100, batchSize: 3);
        var active = log.ActiveSegment;
        var entries = active.IndexEntryCount;
        Assert.True(entries > 3);
        Close(log, cleanShutdown);

        File.Delete(active.IndexPath);

        using var reopened = PartitionLog.Open(_dir.Path, Config, TimeProvider.System);
        Assert.Contains(active.BaseOffset, reopened.Recovery.RebuiltIndexes);
        Assert.Equal(0, reopened.Recovery.ScannedFromPosition);
        Assert.Equal(entries, reopened.ActiveSegment.IndexEntryCount);
        AssertIndexedRead(reopened, 90);
        AssertNumbered(ReadAll(reopened), 0, 100);
    }

    [Fact]
    public void After_a_crash_a_damaged_index_entry_of_the_active_segment_is_replaced_by_full_recovery()
    {
        var log = PartitionLog.Open(_dir.Path, Config, TimeProvider.System);
        AppendNumbered(log, 100, batchSize: 3);
        var active = log.ActiveSegment;
        var entries = active.IndexEntryCount;
        log.Abandon();

        // The last entry now points 1 byte past its batch.
        var last = IndexFile.HeaderSize + (entries - 1) * IndexFile.OffsetEntrySize + 7;
        var bytes = ReadFile(active.IndexPath, last, 1);
        bytes[0]++;
        WriteFile(active.IndexPath, last, bytes);

        using var reopened = PartitionLog.Open(_dir.Path, Config, TimeProvider.System);
        Assert.Null(reopened.Recovery.ActiveStop);
        Assert.Equal(entries, reopened.ActiveSegment.IndexEntryCount); // regenerated from the batches
        AssertIndexedRead(reopened, 95);
        AssertNumbered(ReadAll(reopened), 0, 100);
    }

    [Fact]
    public void A_crash_after_a_roll_truncated_the_old_segment_but_before_the_new_one_existed_resumes_on_the_old_segment()
    {
        var log = PartitionLog.Open(_dir.Path, Config, TimeProvider.System);
        AppendNumbered(log, 50, batchSize: 5);
        log.Roll();
        var newActive = log.ActiveSegment;
        log.Abandon();
        foreach (var path in LogFiles.SegmentPaths(_dir.Path, newActive.BaseOffset))
            File.Delete(path);

        using var reopened = PartitionLog.Open(_dir.Path, Config, TimeProvider.System);
        Assert.Single(reopened.Segments);
        Assert.Equal(Config.SegmentBytes, new FileInfo(reopened.ActiveSegment.LogPath).Length); // extended again
        AppendNumbered(reopened, 50, batchSize: 5);
        AssertNumbered(ReadAll(reopened), 0, 100);
    }

    private static void Close(PartitionLog log, bool cleanly)
    {
        if (cleanly)
            log.Dispose();
        else
            log.Abandon();
    }

    private static void AssertIndexedRead(PartitionLog log, long offset)
    {
        var read = log.Read(offset, maxBytes: 1).Value;
        Assert.Equal(offset, read.Records[0].Offset);
        Assert.Equal(1, read.Diagnostics.IndexLookups);
        Assert.True(read.Diagnostics.StartPosition > 0);
        Assert.True(read.Diagnostics.BytesScanned < 2048, $"scanned {read.Diagnostics.BytesScanned} bytes");
    }

    private static List<int> BatchPositions(LogSegment segment) => segment.BatchHeaders().Select(b => b.Position).ToList();

    private static List<int> BatchPositions(string path, int end)
    {
        var data = ReadFile(path, 0, end);
        var positions = new List<int>();
        var position = 0;
        while (position < end)
        {
            positions.Add(position);
            position += RecordBatch.ReadHeader(data.AsSpan(position)).TotalSize;
        }

        return positions;
    }

    private static byte[] ReadFile(string path, long position, int count)
    {
        using var stream = new FileStream(path, FileMode.Open, FileAccess.Read, FileShare.ReadWrite);
        stream.Position = position;
        var bytes = new byte[count];
        stream.ReadExactly(bytes);
        return bytes;
    }

    private static void WriteFile(string path, long position, ReadOnlySpan<byte> bytes)
    {
        using var stream = new FileStream(path, FileMode.Open, FileAccess.Write, FileShare.ReadWrite);
        stream.Position = position;
        stream.Write(bytes);
    }

    private static void FlipByte(string path, long position)
    {
        var bytes = ReadFile(path, position, 1);
        bytes[0] ^= 0x5A;
        WriteFile(path, position, bytes);
    }
}
