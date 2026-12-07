using Crossdock.Messaging.Storage;
using static Crossdock.Messaging.Tests.TestRecords;

namespace Crossdock.Messaging.Tests;

public sealed class PartitionLogTests : IDisposable
{
    private readonly TempDirectory _dir = new();

    public void Dispose() => _dir.Dispose();

    [Fact]
    public void Appends_get_contiguous_offsets_and_read_back_exactly()
    {
        using var log = PartitionLog.Open(_dir.Path, TestConfigs.Small(), TimeProvider.System);

        var first = log.Append(Range(0, 3)).Value;
        var second = log.Append([new AppendRecord(null, Bytes("no key"), 42, [new RecordHeader("h", Bytes("v"))]), new AppendRecord(Bytes("t"), null)]).Value;

        Assert.Equal((0L, 2L), (first.BaseOffset, first.LastOffset));
        Assert.Equal((3L, 4L, 5L), (second.BaseOffset, second.LastOffset, second.LogEndOffset));
        var records = ReadAll(log);
        AssertNumbered(records.Take(3).ToList(), 0, 3);
        Assert.Equal((3L, 42L, "no key"), (records[3].Offset, records[3].Timestamp, Text(records[3].Value)));
        Assert.Equal("h", Assert.Single(records[3].Headers).Key);
        Assert.True(records[4].IsTombstone);
    }

    [Fact]
    public void A_read_from_inside_a_batch_starts_at_that_offset_and_respects_max_bytes_but_returns_at_least_one_batch()
    {
        using var log = PartitionLog.Open(_dir.Path, TestConfigs.Small(), TimeProvider.System);
        AppendNumbered(log, 100, batchSize: 10);

        var fromMiddle = log.Read(15, maxBytes: 1).Value;
        Assert.Equal(15, fromMiddle.Records[0].Offset);
        Assert.Equal(19, fromMiddle.Records[^1].Offset); // one whole batch, although it is larger than maxBytes
        Assert.Equal(20, fromMiddle.NextOffset);

        var atEnd = log.Read(100).Value;
        Assert.Empty(atEnd.Records);
        Assert.Equal(100, atEnd.NextOffset);
    }

    [Fact]
    public void Offsets_outside_the_log_are_an_expected_error()
    {
        using var log = PartitionLog.Open(_dir.Path, TestConfigs.Small(), TimeProvider.System);
        AppendNumbered(log, 5);

        var error = log.Read(6).Error;
        Assert.Equal(ReadErrorCode.OffsetOutOfRange, error.Code);
        Assert.Equal((0L, 5L), (error.LogStartOffset, error.LogEndOffset));
        Assert.True(log.Read(-1).IsFailure);
    }

    [Fact]
    public void Append_rejects_empty_batches_batches_larger_than_a_segment_and_keyless_records_on_compacted_logs()
    {
        using (var log = PartitionLog.Open(_dir.Sub("a"), TestConfigs.Small(segmentBytes: 4096), TimeProvider.System))
        {
            Assert.Equal(AppendErrorCode.Empty, log.Append([]).Error.Code);
            Assert.Equal(AppendErrorCode.BatchTooLarge, log.Append([new AppendRecord(null, new byte[5000])]).Error.Code);
            Assert.Equal(0, log.LogEndOffset);
        }

        using var compacted = PartitionLog.Open(_dir.Sub("b"), TestConfigs.Small() with { CleanupPolicy = CleanupPolicy.Compact }, TimeProvider.System);
        Assert.Equal(AppendErrorCode.KeyRequired, compacted.Append([new AppendRecord(null, Bytes("v"))]).Error.Code);
    }

    [Fact]
    public void The_active_segment_is_preallocated_and_a_roll_truncates_it_and_its_indexes_to_their_real_length()
    {
        var config = TestConfigs.Small(segmentBytes: 16 * 1024, indexIntervalBytes: 512);
        using var log = PartitionLog.Open(_dir.Path, config, TimeProvider.System);
        Assert.Equal(config.SegmentBytes, new FileInfo(log.ActiveSegment.LogPath).Length);

        AppendNumbered(log, 1000, batchSize: 7);

        Assert.True(log.Segments.Count > 3);
        foreach (var closed in log.Segments.Take(log.Segments.Count - 1))
        {
            Assert.False(closed.IsActive);
            Assert.Equal(closed.Size, new FileInfo(closed.LogPath).Length);
            Assert.True(closed.Size <= config.SegmentBytes);
            Assert.Equal(IndexFile.HeaderSize + closed.IndexEntryCount * IndexFile.OffsetEntrySize, new FileInfo(closed.IndexPath).Length);
            Assert.Equal(IndexFile.HeaderSize + closed.TimeIndexEntryCount * IndexFile.TimeEntrySize, new FileInfo(closed.TimeIndexPath).Length);
            Assert.True(closed.IndexEntryCount > 0);
        }

        Assert.Equal(config.SegmentBytes, new FileInfo(log.ActiveSegment.LogPath).Length);
        for (var i = 1; i < log.Segments.Count; i++)
            Assert.Equal(log.Segments[i - 1].NextOffset, log.Segments[i].BaseOffset);
        AssertNumbered(ReadAll(log), 0, 1000);
    }

    [Fact]
    public void A_segment_rolls_when_its_first_record_is_older_than_segment_ms()
    {
        var time = new ManualTimeProvider();
        using var log = PartitionLog.Open(_dir.Path, TestConfigs.Small() with { SegmentMs = 60_000 }, time);

        AppendNumbered(log, 5);
        time.Advance(TimeSpan.FromSeconds(59));
        AppendNumbered(log, 5);
        Assert.Single(log.Segments);

        time.Advance(TimeSpan.FromSeconds(2));
        AppendNumbered(log, 5);
        Assert.Equal(2, log.Segments.Count);
        Assert.Equal(10, log.ActiveSegment.BaseOffset);
    }

    [Fact]
    public void Producer_timestamps_far_in_the_past_do_not_roll_a_segment_on_every_append()
    {
        using var log = PartitionLog.Open(_dir.Path, TestConfigs.Small() with { SegmentMs = 60_000 }, TimeProvider.System);

        for (var i = 0; i < 50; i++)
            Assert.True(log.Append([Numbered(i, timestamp: 1_000 + i)]).IsSuccess); // 1970

        Assert.Single(log.Segments);
    }

    [Fact]
    public void A_read_at_a_random_offset_seeks_through_the_sparse_index_and_scans_only_a_short_stretch()
    {
        var config = TestConfigs.Small(segmentBytes: 8 * 1024 * 1024, indexIntervalBytes: 4096);
        using var log = PartitionLog.Open(_dir.Path, config, TimeProvider.System);
        AppendNumbered(log, 60_000, batchSize: 5); // about 4 MB in one segment
        Assert.Single(log.Segments);
        Assert.True(log.ActiveSegment.IndexEntryCount > 500);

        var random = new Random(156);
        for (var i = 0; i < 200; i++)
        {
            var offset = random.NextInt64(0, 60_000);
            var result = log.Read(offset, maxBytes: 1).Value;

            Assert.Equal(offset, result.Records[0].Offset);
            Assert.Equal(1, result.Diagnostics.IndexLookups);
            // Binary search to the entry at or before the offset, then at most one index interval plus the target batch.
            Assert.True(result.Diagnostics.BytesScanned <= config.IndexIntervalBytes + 2 * 1024,
                $"offset {offset}: scanned {result.Diagnostics.BytesScanned} bytes");
            if (offset > 1000)
                Assert.True(result.Diagnostics.StartPosition > 0);
        }
    }

    [Fact]
    public void A_timestamp_lookup_uses_the_time_index_and_finds_the_first_record_at_or_after_it()
    {
        using var log = PartitionLog.Open(_dir.Path, TestConfigs.Small(segmentBytes: 32 * 1024, indexIntervalBytes: 256), TimeProvider.System);
        for (var i = 0; i < 3000; i++)
            Assert.True(log.Append([Numbered(i, timestamp: 1_000_000 + i * 10)]).IsSuccess);
        Assert.True(log.Segments.Count > 2);

        Assert.Equal(0, log.FindOffsetByTimestamp(0));
        Assert.Equal(1234, log.FindOffsetByTimestamp(1_000_000 + 12_340));
        Assert.Equal(1235, log.FindOffsetByTimestamp(1_000_000 + 12_341));
        Assert.Equal(2999, log.FindOffsetByTimestamp(1_000_000 + 29_990));
        Assert.Null(log.FindOffsetByTimestamp(1_000_000 + 29_991));
    }

    [Fact]
    public async Task Readers_running_during_appends_and_rolls_never_see_a_partial_batch()
    {
        using var log = PartitionLog.Open(_dir.Path, TestConfigs.Small(segmentBytes: 32 * 1024, indexIntervalBytes: 256), TimeProvider.System);
        const int total = 20_000;
        using var stop = new CancellationTokenSource();
        var failures = new List<string>();

        var readers = Enumerable.Range(0, 3).Select(_ => Task.Run(() =>
        {
            long next = 0;
            while (!stop.IsCancellationRequested || next < log.LogEndOffset)
            {
                var result = log.Read(next, 4096);
                if (result.IsFailure)
                {
                    lock (failures)
                        failures.Add(result.Error.Message);
                    return;
                }

                foreach (var record in result.Value.Records)
                {
                    if (record.Offset != next || !record.Value!.AsSpan().SequenceEqual(Value(next)))
                    {
                        lock (failures)
                            failures.Add($"expected {next}, got {record.Offset}");
                        return;
                    }

                    next++;
                }
            }
        })).ToList();

        AppendNumbered(log, total, batchSize: 3);
        stop.Cancel();
        await Task.WhenAll(readers).WaitAsync(TimeSpan.FromMinutes(1));

        Assert.Empty(failures);
        Assert.True(log.Segments.Count > 10);
    }

    [Fact]
    public void A_clean_close_leaves_a_marker_and_reopening_trusts_the_sealed_indexes()
    {
        var config = TestConfigs.Small(segmentBytes: 16 * 1024, indexIntervalBytes: 256);
        using (var log = PartitionLog.Open(_dir.Path, config, TimeProvider.System))
            AppendNumbered(log, 1000);

        Assert.True(File.Exists(Path.Combine(_dir.Path, LogFiles.CleanShutdownMarker)));

        using (var log = PartitionLog.Open(_dir.Path, config, TimeProvider.System))
        {
            Assert.True(log.Recovery.CleanShutdown);
            Assert.Empty(log.Recovery.RebuiltIndexes);
            Assert.Equal(0, log.Recovery.TruncatedBytes);
            Assert.True(log.Recovery.ScannedFromPosition > 0, "recovery resumes at the last index entry");
            Assert.False(File.Exists(Path.Combine(_dir.Path, LogFiles.CleanShutdownMarker)), "the marker is removed while the log is open");

            AppendNumbered(log, 500);
            AssertNumbered(ReadAll(log), 0, 1500);
        }
    }

    [Fact]
    public void A_log_directory_can_be_open_in_only_one_place()
    {
        using var log = PartitionLog.Open(_dir.Path, TestConfigs.Small(), TimeProvider.System);

        Assert.ThrowsAny<IOException>(() => PartitionLog.Open(_dir.Path, TestConfigs.Small(), TimeProvider.System));
    }

    [Fact]
    public void Fsync_left_to_the_OS_acknowledges_without_flushing()
    {
        using var log = PartitionLog.Open(_dir.Path, TestConfigs.Small(), TimeProvider.System);
        AppendNumbered(log, 100);

        Assert.Equal(0, log.FlushCount);
        Assert.Equal(0, log.FlushedOffset);
        Assert.Equal(100, log.LogEndOffset);
    }

    [Fact]
    public void Fsync_before_acknowledgement_flushes_every_append_before_it_returns()
    {
        using var log = PartitionLog.Open(_dir.Path, TestConfigs.Small() with { FsyncPolicy = FsyncPolicy.BeforeAcknowledgement }, TimeProvider.System);

        for (var i = 1; i <= 20; i++)
        {
            var appended = log.Append(Range(log.LogEndOffset, 3)).Value;
            Assert.Equal(appended.LogEndOffset, log.FlushedOffset);
            Assert.Equal(i, log.FlushCount);
        }
    }

    [Fact]
    public void Periodic_fsync_with_a_message_count_flushes_once_N_records_are_unflushed()
    {
        using var log = PartitionLog.Open(_dir.Path, TestConfigs.Small() with { FsyncPolicy = new FsyncPolicy.Periodic(Messages: 10, IntervalMs: null) }, TimeProvider.System);

        AppendNumbered(log, 9, batchSize: 3);
        Assert.Equal(0, log.FlushCount);
        AppendNumbered(log, 3, batchSize: 3);
        Assert.Equal((1L, 12L), (log.FlushCount, log.FlushedOffset));
        AppendNumbered(log, 30, batchSize: 5);
        Assert.Equal((4L, 42L), (log.FlushCount, log.FlushedOffset));
    }

    [Fact]
    public void Periodic_fsync_with_an_interval_flushes_on_append_once_the_interval_has_passed()
    {
        var time = new ManualTimeProvider();
        using var log = PartitionLog.Open(_dir.Path, TestConfigs.Small() with { FsyncPolicy = new FsyncPolicy.Periodic(Messages: null, IntervalMs: 60_000) }, time);

        AppendNumbered(log, 10);
        Assert.Equal(0, log.FlushCount);
        time.Advance(TimeSpan.FromMinutes(1));
        AppendNumbered(log, 1, batchSize: 1);
        Assert.Equal((1L, 11L), (log.FlushCount, log.FlushedOffset));
    }

    [Fact]
    public void Periodic_fsync_with_both_limits_flushes_at_whichever_is_reached_first()
    {
        var time = new ManualTimeProvider();
        using var log = PartitionLog.Open(_dir.Path, TestConfigs.Small() with { FsyncPolicy = new FsyncPolicy.Periodic(Messages: 10, IntervalMs: 60_000) }, time);

        // The message count is reached first.
        AppendNumbered(log, 10, batchSize: 5);
        Assert.Equal((1L, 10L), (log.FlushCount, log.FlushedOffset));

        // Then the interval: a minute passes with only 3 records unflushed.
        AppendNumbered(log, 2, batchSize: 1);
        Assert.Equal(1, log.FlushCount);
        time.Advance(TimeSpan.FromMinutes(1));
        AppendNumbered(log, 1, batchSize: 1);
        Assert.Equal((2L, 13L), (log.FlushCount, log.FlushedOffset));

        // The interval restarts at every flush, whichever limit caused it.
        time.Advance(TimeSpan.FromSeconds(30));
        AppendNumbered(log, 10, batchSize: 10);
        Assert.Equal((3L, 23L), (log.FlushCount, log.FlushedOffset));
        time.Advance(TimeSpan.FromSeconds(30));
        AppendNumbered(log, 1, batchSize: 1);
        Assert.Equal(3, log.FlushCount);
    }

    [Fact]
    public async Task Periodic_fsync_with_an_interval_also_flushes_on_a_timer_when_appends_stop()
    {
        using var log = PartitionLog.Open(_dir.Path, TestConfigs.Small() with { FsyncPolicy = new FsyncPolicy.Periodic(Messages: 1000, IntervalMs: 20) }, TimeProvider.System);
        AppendNumbered(log, 1, batchSize: 1);

        var deadline = DateTime.UtcNow.AddSeconds(10);
        while (log.FlushedOffset < 1 && DateTime.UtcNow < deadline)
            await Task.Delay(10);

        Assert.Equal(1, log.FlushedOffset);
    }
}
