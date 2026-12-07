using Crossdock.Messaging.Storage;
using static Crossdock.Messaging.Tests.TestRecords;

namespace Crossdock.Messaging.Tests;

public sealed class RetentionTests : IDisposable
{
    private readonly TempDirectory _dir = new();

    public void Dispose() => _dir.Dispose();

    [Fact]
    public void Closed_segments_whose_newest_record_is_older_than_retention_ms_are_deleted_and_the_active_one_never_is()
    {
        var time = new ManualTimeProvider();
        var config = TestConfigs.Small() with { RetentionMs = 60 * 60 * 1000 };
        using var log = PartitionLog.Open(_dir.Path, config, time);

        // Three closed segments written an hour apart, then the active one.
        for (var hour = 0; hour < 3; hour++)
        {
            AppendNumbered(log, 20);
            log.Roll();
            time.Advance(TimeSpan.FromHours(1));
        }

        AppendNumbered(log, 20);
        var first = log.Segments[0];
        Assert.Equal(4, log.Segments.Count);

        // Now: segment 0 is 3 h old, 1 is 2 h old, 2 is 1 h old (exactly the limit, so kept), the active one is new.
        Assert.Equal(2, log.ApplyRetention());

        Assert.Equal(2, log.Segments.Count);
        Assert.Equal(40, log.LogStartOffset);
        Assert.False(File.Exists(first.LogPath));
        Assert.False(File.Exists(first.IndexPath));
        Assert.Empty(Directory.GetFiles(_dir.Path, "*" + LogFiles.DeletedSuffix));
        Assert.Equal(ReadErrorCode.OffsetOutOfRange, log.Read(39).Error.Code);
        AssertNumbered(ReadAll(log), 40, 80);

        time.Advance(TimeSpan.FromDays(30));
        Assert.Equal(1, log.ApplyRetention());
        Assert.Single(log.Segments); // the active segment stays, however old
        Assert.Equal(60, log.LogStartOffset);
        AssertNumbered(ReadAll(log), 60, 80);
    }

    [Fact]
    public void Oldest_segments_are_deleted_while_the_log_is_larger_than_retention_bytes()
    {
        var config = TestConfigs.Small(segmentBytes: 8 * 1024) with { RetentionBytes = 20 * 1024 };
        using var log = PartitionLog.Open(_dir.Path, config, TimeProvider.System);
        AppendNumbered(log, 2000, batchSize: 5);
        var before = log.Size;
        Assert.True(before > 3 * config.RetentionBytes);

        var deleted = log.ApplyRetention();

        Assert.True(deleted > 0);
        Assert.True(log.Size <= config.RetentionBytes + config.SegmentBytes, $"{log.Size} bytes left");
        Assert.True(log.Size - log.Segments[0].Size < config.RetentionBytes, "no more segments may go");
        AssertNumbered(ReadAll(log), log.LogStartOffset, 2000);
        Assert.Equal(log.Segments[0].BaseOffset, log.LogStartOffset);
    }

    [Fact]
    public void A_compact_only_log_is_never_shortened_by_retention()
    {
        var time = new ManualTimeProvider();
        using var log = PartitionLog.Open(_dir.Path, TestConfigs.Small() with { CleanupPolicy = CleanupPolicy.Compact, RetentionMs = 1 }, time);
        AppendNumbered(log, 20);
        log.Roll();
        time.Advance(TimeSpan.FromDays(1));

        Assert.Equal(0, log.ApplyRetention());
        Assert.Equal(2, log.Segments.Count);
    }

    [Fact]
    public void Retention_survives_a_reopen_and_the_log_start_follows_the_first_remaining_segment()
    {
        var time = new ManualTimeProvider();
        var config = TestConfigs.Small() with { RetentionMs = 1000 };
        using (var log = PartitionLog.Open(_dir.Path, config, time))
        {
            AppendNumbered(log, 30);
            log.Roll();
            AppendNumbered(log, 30);
            time.Advance(TimeSpan.FromSeconds(2));
            Assert.Equal(1, log.ApplyRetention());
        }

        using var reopened = PartitionLog.Open(_dir.Path, config, time);
        Assert.Equal(30, reopened.LogStartOffset);
        AssertNumbered(ReadAll(reopened), 30, 60);
    }
}
