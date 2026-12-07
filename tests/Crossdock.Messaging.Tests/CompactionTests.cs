using Crossdock.Messaging.Storage;
using static Crossdock.Messaging.Tests.TestRecords;

namespace Crossdock.Messaging.Tests;

public sealed class CompactionTests : IDisposable
{
    private static readonly LogConfig Compacted = TestConfigs.Small(segmentBytes: 16 * 1024, indexIntervalBytes: 256) with
    {
        CleanupPolicy = CleanupPolicy.Compact,
    };

    private readonly TempDirectory _dir = new();
    private readonly ManualTimeProvider _time = new();
    private readonly OffsetMap _map = new(1024 * 1024);

    public void Dispose() => _dir.Dispose();

    [Fact]
    public void Compaction_leaves_exactly_one_record_per_key_the_latest_with_its_original_offset()
    {
        using var log = PartitionLog.Open(_dir.Path, Compacted, _time);
        var latest = WriteVersions(log, keys: 100, versions: 20);
        log.Roll();
        var segmentsBefore = log.Segments.Count;
        var end = log.LogEndOffset;

        var result = log.Compact(_map);

        Assert.True(result.Ran);
        Assert.Equal(100 * 19, result.RecordsRemoved);
        var records = ReadAll(log);
        Assert.Equal(100, records.Count);
        Assert.Equal(100, records.Select(r => Text(r.Key)).Distinct().Count());
        foreach (var record in records)
        {
            Assert.Equal(latest[Text(record.Key)], record.Offset); // offsets never change; gaps are allowed
            Assert.Equal($"{Text(record.Key)}@{record.Offset}", Text(record.Value));
        }

        Assert.Equal(end, log.LogEndOffset);
        Assert.True(log.Segments.Count <= segmentsBefore);
        Assert.Empty(Directory.GetFiles(_dir.Path, "*.swap").Concat(Directory.GetFiles(_dir.Path, "*.cleaned")).Concat(Directory.GetFiles(_dir.Path, "*.deleted")));
    }

    [Fact]
    public void A_tombstone_hides_its_key_at_once_and_is_itself_removed_after_the_tombstone_retention()
    {
        using var log = PartitionLog.Open(_dir.Path, Compacted, _time);
        WriteVersions(log, keys: 10, versions: 3);
        Assert.True(log.Append([new AppendRecord(Bytes("key-3"), null)]).IsSuccess);
        log.Roll();

        Assert.True(log.Compact(_map).Ran);
        var afterFirst = ReadAll(log);
        Assert.Equal(10, afterFirst.Count);
        Assert.True(Assert.Single(afterFirst, r => Text(r.Key) == "key-3").IsTombstone); // kept so consumers can see the delete

        _time.Advance(TimeSpan.FromMilliseconds(Compacted.DeleteRetentionMs - 1));
        Assert.False(log.Compact(_map).Ran); // nothing dirty and no tombstone due yet

        _time.Advance(TimeSpan.FromMilliseconds(1));
        var second = log.Compact(_map);
        Assert.True(second.Ran);
        Assert.Equal(1, second.TombstonesRemoved);
        var afterSecond = ReadAll(log);
        Assert.Equal(9, afterSecond.Count);
        Assert.DoesNotContain(afterSecond, r => Text(r.Key) == "key-3");
    }

    [Fact]
    public void Only_closed_segments_are_compacted_and_only_once_the_dirty_ratio_reaches_the_threshold()
    {
        using var log = PartitionLog.Open(_dir.Path, Compacted with { MinCleanableDirtyRatio = 0.5 }, _time);
        WriteVersions(log, keys: 50, versions: 10);
        log.Roll();
        Assert.True(log.Compact(_map).Ran);

        // A little new data: the dirty ratio is well below 0.5.
        WriteVersions(log, keys: 2, versions: 1);
        log.Roll();
        var skipped = log.Compact(_map);
        Assert.False(skipped.Ran);
        Assert.InRange(skipped.DirtyRatio, 0.0001, 0.5);

        // Plenty of new data, then duplicates that stay in the active segment.
        WriteVersions(log, keys: 50, versions: 10);
        log.Roll();
        var activeBase = log.ActiveSegment.BaseOffset;
        WriteVersions(log, keys: 5, versions: 4);

        var ran = log.Compact(_map);
        Assert.True(ran.Ran, $"dirty ratio {ran.DirtyRatio}");
        Assert.Equal(20, ReadAll(log, activeBase).Count); // the active segment's 4 versions of 5 keys are untouched
        Assert.Equal(50, ReadAll(log).Count(r => r.Offset < activeBase));
    }

    [Fact]
    public void A_compacted_log_reads_the_same_after_a_clean_or_unclean_reopen_and_remembers_its_cleaner_checkpoint()
    {
        List<(long, string)> expected;
        long checkpoint;
        var log = PartitionLog.Open(_dir.Path, Compacted, _time);
        WriteVersions(log, keys: 30, versions: 5);
        log.Roll();
        log.Compact(_map);
        expected = ReadAll(log).Select(r => (r.Offset, Text(r.Value))).ToList();
        checkpoint = log.CleanerCheckpoint;
        log.Abandon();

        using (var reopened = PartitionLog.Open(_dir.Path, Compacted, _time))
        {
            Assert.Equal(expected, ReadAll(reopened).Select(r => (r.Offset, Text(r.Value))));
            Assert.Equal(checkpoint, reopened.CleanerCheckpoint);
            Assert.True(reopened.Read(expected[5].Item1).Value.Diagnostics.IndexLookups <= 1);
        }

        using var again = PartitionLog.Open(_dir.Path, Compacted, _time);
        Assert.True(again.Recovery.CleanShutdown);
        Assert.Equal(expected, ReadAll(again).Select(r => (r.Offset, Text(r.Value))));
    }

    [Fact]
    public void A_swap_interrupted_by_a_crash_is_finished_when_the_log_opens()
    {
        // The same writes in two directories; only one is compacted. 2000 distinct keys, then new versions of the first 100,
        // so every group keeps records. Each closed segment is nearly full, so each is its own compaction group.
        var compactedDir = _dir.Sub("compacted");
        var originalDir = _dir.Sub("original");
        foreach (var dir in new[] { compactedDir, originalDir })
        {
            using var log = PartitionLog.Open(dir, Compacted, _time);
            WriteVersions(log, keys: 2000, versions: 1);
            WriteVersions(log, keys: 100, versions: 1);
            log.Roll();
            if (dir == compactedDir)
                Assert.True(log.Compact(_map).Ran);
        }

        List<(long Offset, string Value)> compacted, original;
        long firstGroupEnd;
        using (var log = PartitionLog.Open(compactedDir, Compacted, _time))
        {
            compacted = ReadAll(log).Select(r => (r.Offset, Text(r.Value))).ToList();
            firstGroupEnd = log.Segments[1].BaseOffset;
        }

        using (var log = PartitionLog.Open(originalDir, Compacted, _time))
        {
            original = ReadAll(log).Select(r => (r.Offset, Text(r.Value))).ToList();
            Assert.Equal(firstGroupEnd, log.Segments[1].BaseOffset);
        }

        // The crash: the first group's cleaned segment is complete as *.swap files, its original was already renamed to
        // *.deleted, and an unfinished *.cleaned file of another group is lying around.
        var first = LogFiles.Name(0);
        foreach (var extension in new[] { LogFiles.LogExtension, LogFiles.IndexExtension, LogFiles.TimeIndexExtension })
        {
            File.Copy(Path.Combine(compactedDir, first + extension), Path.Combine(originalDir, first + extension + LogFiles.SwapSuffix));
            File.Move(Path.Combine(originalDir, first + extension), Path.Combine(originalDir, first + extension + LogFiles.DeletedSuffix));
        }

        File.WriteAllBytes(Path.Combine(originalDir, LogFiles.Name(firstGroupEnd) + LogFiles.LogExtension + LogFiles.CleanedSuffix), [1, 2, 3]);

        using var recovered = PartitionLog.Open(originalDir, Compacted, _time);
        Assert.Equal(1, recovered.Recovery.CompletedSwaps);
        Assert.Empty(Directory.GetFiles(originalDir, "*.swap").Concat(Directory.GetFiles(originalDir, "*.deleted")).Concat(Directory.GetFiles(originalDir, "*.cleaned")));
        var expected = compacted.Where(r => r.Offset < firstGroupEnd).Concat(original.Where(r => r.Offset >= firstGroupEnd));
        Assert.Equal(expected, ReadAll(recovered).Select(r => (r.Offset, Text(r.Value))));
    }

    [Fact]
    public async Task The_background_cleaner_compacts_and_applies_retention_without_being_asked()
    {
        using var log = PartitionLog.Open(_dir.Path, Compacted with { CleanupPolicy = CleanupPolicy.DeleteAndCompact }, TimeProvider.System);
        WriteVersions(log, keys: 10, versions: 10);
        log.Roll();
        await using var cleaner = new LogCleaner(TimeSpan.FromMilliseconds(20), TimeProvider.System, offsetMapBytes: 1024 * 1024);
        cleaner.Register(log);
        cleaner.Start();

        var deadline = DateTime.UtcNow.AddSeconds(20);
        while (log.CleanerCheckpoint == 0 && DateTime.UtcNow < deadline)
            await Task.Delay(20);

        Assert.True(log.CleanerCheckpoint > 0);
        Assert.Equal(10, ReadAll(log).Count);
        Assert.Empty(cleaner.Errors);
    }

    [Fact]
    public void With_a_tiny_offset_map_compaction_takes_several_passes_and_leaves_the_same_log_as_one_pass()
    {
        // The same writes in two directories: versions, tombstones that expire before compaction, keys written again after
        // their tombstone, and fresh tombstones. One is compacted with a map that holds every key, one with the smallest map.
        var onePassDir = _dir.Sub("one-pass");
        var multiPassDir = _dir.Sub("multi-pass");
        var tiny = new OffsetMap(OffsetMap.MinBytes);
        var results = new Dictionary<string, CompactionResult>();
        var time = new ManualTimeProvider();
        var config = Compacted with { SegmentBytes = 4096 };
        foreach (var (dir, map) in new[] { (onePassDir, _map), (multiPassDir, tiny) })
        {
            var clock = new ManualTimeProvider();
            using var log = PartitionLog.Open(dir, config, clock);
            WriteVersions(log, keys: 200, versions: 4);
            WriteTombstones(log, from: 0, to: 60);
            clock.Advance(TimeSpan.FromMilliseconds(Compacted.DeleteRetentionMs + 1));
            WriteVersions(log, keys: 20, versions: 2); // keys 0-19 come back after their tombstones
            WriteTombstones(log, from: 150, to: 170); // not yet expired
            log.Roll();
            Assert.True(log.Segments.Count > 8, $"{log.Segments.Count} segments");

            results[dir] = log.Compact(map);
            Assert.True(results[dir].Ran);
            Assert.Equal(log.Segments[^1].BaseOffset, log.CleanerCheckpoint);
        }

        Assert.Equal(1, results[onePassDir].Passes);
        Assert.True(results[multiPassDir].Passes > 10, $"{results[multiPassDir].Passes} passes");
        Assert.Equal(results[onePassDir].RecordsRemoved, results[multiPassDir].RecordsRemoved);
        Assert.Equal(40, results[onePassDir].TombstonesRemoved); // keys 20-59: keys 0-19 were written again
        // The tombstones of keys 0-19 are removed either way. One pass sees the later values and counts them as obsolete
        // records; a pass that maps a tombstone but not the later value removes it as an expired tombstone.
        Assert.InRange(results[multiPassDir].TombstonesRemoved, 40, 60);
        Assert.True(tiny.PeakCount <= tiny.Capacity);

        List<(long, string, bool)> Contents(string dir)
        {
            using var log = PartitionLog.Open(dir, config, time);
            return ReadAll(log).Select(r => (r.Offset, Text(r.Key) + "=" + Text(r.Value), r.IsTombstone)).ToList();
        }

        var expected = Contents(onePassDir);
        Assert.Equal(200 - 40, expected.Count);
        Assert.Equal(20, expected.Count(r => r.Item3));
        Assert.Equal(expected, Contents(multiPassDir));
    }

    [Fact]
    public void A_pass_that_stops_inside_a_segment_keeps_every_record_past_the_mapped_range_and_the_next_pass_finishes()
    {
        // 30 distinct keys in one batch each, all in one segment, then a second version of each: a map that holds 11 keys
        // ends its first pass in the middle of the first segment.
        var tiny = new OffsetMap(OffsetMap.MinBytes);
        using var log = PartitionLog.Open(_dir.Path, Compacted, _time);
        for (var round = 0; round < 2; round++)
        {
            for (var k = 0; k < 30; k++)
                Assert.True(log.Append([new AppendRecord(Bytes($"key-{k}"), Bytes($"v{round}"))]).IsSuccess);
        }

        log.Roll();
        var result = log.Compact(tiny);

        Assert.True(result.Passes >= 3, $"{result.Passes} passes");
        Assert.Equal(30, result.RecordsRemoved);
        var records = ReadAll(log);
        Assert.Equal(Enumerable.Range(30, 30).Select(i => (long)i), records.Select(r => r.Offset));
        Assert.All(records, r => Assert.Equal("v1", Text(r.Value)));
    }

    [Fact]
    public void An_expired_tombstone_past_the_mapped_range_is_kept_until_a_pass_maps_it_so_an_old_value_never_comes_back()
    {
        // key-0's value is first; its tombstone comes after more keys than the tiny map holds. Removing the tombstone in the
        // first pass, before key-0's value is known to be obsolete, would bring the value back.
        var tiny = new OffsetMap(OffsetMap.MinBytes);
        using var log = PartitionLog.Open(_dir.Path, Compacted, _time);
        Assert.True(log.Append([new AppendRecord(Bytes("key-0"), Bytes("old"))]).IsSuccess);
        for (var k = 1; k <= 40; k++)
            Assert.True(log.Append([new AppendRecord(Bytes($"key-{k}"), Bytes("v"))]).IsSuccess);
        Assert.True(log.Append([new AppendRecord(Bytes("key-0"), null)]).IsSuccess);
        _time.Advance(TimeSpan.FromMilliseconds(Compacted.DeleteRetentionMs + 1));
        log.Roll();

        var result = log.Compact(tiny);

        Assert.True(result.Passes > 1);
        Assert.Equal(1, result.TombstonesRemoved);
        var records = ReadAll(log);
        Assert.DoesNotContain(records, r => Text(r.Key) == "key-0");
        Assert.Equal(40, records.Count);
    }

    private static void WriteTombstones(PartitionLog log, int from, int to)
    {
        for (var k = from; k < to; k += 5)
        {
            var batch = Enumerable.Range(k, Math.Min(5, to - k)).Select(j => new AppendRecord(Bytes($"key-{j}"), null)).ToList();
            Assert.True(log.Append(batch).IsSuccess);
        }
    }

    /// <summary>Writes <paramref name="versions"/> rounds over <paramref name="keys"/> keys ("key-i"); returns each key's last offset.</summary>
    private static Dictionary<string, long> WriteVersions(PartitionLog log, int keys, int versions)
    {
        var latest = new Dictionary<string, long>();
        for (var v = 0; v < versions; v++)
        {
            for (var k = 0; k < keys; k += 5)
            {
                var batch = new List<AppendRecord>();
                for (var j = k; j < Math.Min(k + 5, keys); j++)
                {
                    var offset = log.LogEndOffset + batch.Count;
                    batch.Add(new AppendRecord(Bytes($"key-{j}"), Bytes($"key-{j}@{offset}")));
                    latest[$"key-{j}"] = offset;
                }

                Assert.True(log.Append(batch).IsSuccess);
            }
        }

        return latest;
    }
}
