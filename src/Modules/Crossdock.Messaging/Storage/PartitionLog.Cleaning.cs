namespace Crossdock.Messaging.Storage;

/// <summary>The outcome of one compaction run: <see cref="Passes"/> map-and-clean passes over the dirty section.</summary>
internal sealed record CompactionResult(bool Ran, double DirtyRatio, int SegmentsBefore, int SegmentsAfter, long RecordsRemoved, long TombstonesRemoved, int Passes)
{
    public static CompactionResult Skipped(double dirtyRatio, int segments) => new(false, dirtyRatio, segments, segments, 0, 0, 0);
}

// Retention and compaction. Both run under the maintenance lock and only ever change closed segments, so they never block
// appends. A segment they remove is retired (readers drain), renamed to *.deleted, and then deleted.
internal sealed partial class PartitionLog
{
    private long _cleanerCheckpoint;
    private long _nextTombstoneExpiry = long.MinValue; // unknown after open: the first pass looks for expired tombstones

    /// <summary>Where the dirty (not yet compacted) part of the closed segments starts.</summary>
    public long CleanerCheckpoint => Interlocked.Read(ref _cleanerCheckpoint);

    /// <summary>
    /// Deletes whole closed segments, oldest first, while the oldest is older than retention.ms (by its largest record
    /// timestamp) or the log is larger than retention.bytes without it. Returns the number deleted.
    /// </summary>
    public int ApplyRetention()
    {
        if (!Config.DeletesOldSegments)
            return 0;

        _maintenance.Wait();
        try
        {
            if (_disposed)
                return 0;

            var now = NowMs();
            var segments = _segments;
            var total = segments.Sum(s => (long)s.Size);
            var doomed = new List<LogSegment>();
            foreach (var segment in segments.Take(segments.Length - 1))
            {
                var expired = segment.IsEmpty || now - segment.MaxTimestamp > Config.RetentionMs;
                var oversize = Config.RetentionBytes is { } limit && total - segment.Size >= limit;
                if (!expired && !oversize)
                    break;
                doomed.Add(segment);
                total -= segment.Size;
            }

            if (doomed.Count > 0)
                Remove(doomed);
            return doomed.Count;
        }
        finally
        {
            _maintenance.Release();
        }
    }

    /// <summary>
    /// The retention hold of an exchange log: deletes the closed segments, oldest first, whose every record is below
    /// <paramref name="holdOffset"/> (no live pointer references them and every delivery from them has finished). The active
    /// segment is never deleted. Returns the number deleted.
    /// </summary>
    public int ApplyHold(long holdOffset)
    {
        _maintenance.Wait();
        try
        {
            if (_disposed)
                return 0;

            var segments = _segments;
            var doomed = new List<LogSegment>();
            foreach (var segment in segments.Take(segments.Length - 1))
            {
                if (segment.NextOffset > holdOffset)
                    break;
                doomed.Add(segment);
            }

            if (doomed.Count > 0)
                Remove(doomed);
            return doomed.Count;
        }
        finally
        {
            _maintenance.Release();
        }
    }

    /// <summary>
    /// Compacts the closed segments, when the dirty ratio reaches min.cleanable.dirty.ratio or a tombstone's retention has run
    /// out. Keeps the latest record of each key (and unexpired tombstones), writes the survivors into new segments with their
    /// original offsets, and swaps them in atomically.
    /// </summary>
    /// <remarks>
    /// The latest offset of each key comes from <paramref name="map"/>, which has a fixed size. When the dirty section has more
    /// keys than the map holds, the run takes several passes: map the dirty records from the checkpoint on until the map is
    /// full, clean every closed segment up to there, move the checkpoint to the first record not mapped, and repeat. A record
    /// past the mapped range is always kept in that pass, so each pass is correct on its own, and the last pass leaves the same
    /// records as one pass with an unbounded map would.
    /// </remarks>
    public CompactionResult Compact(OffsetMap map)
    {
        ArgumentNullException.ThrowIfNull(map);
        var segmentsNow = _segments.Length;
        if (!Config.Compacts)
            return CompactionResult.Skipped(0, segmentsNow);

        _maintenance.Wait();
        try
        {
            if (_disposed)
                return CompactionResult.Skipped(0, segmentsNow);

            var now = NowMs();
            var segments = _segments;
            var closed = segments[..^1];
            if (closed.Length == 0)
                return CompactionResult.Skipped(0, segments.Length);

            var firstDirty = Math.Max(CleanerCheckpoint, closed[0].BaseOffset);
            var dirtyBytes = closed.Where(s => s.NextOffset > firstDirty).Sum(s => (long)s.Size);
            var totalBytes = closed.Sum(s => (long)s.Size);
            var ratio = totalBytes == 0 ? 0 : (double)dirtyBytes / totalBytes;
            var tombstonesDue = now >= _nextTombstoneExpiry;
            if (!(dirtyBytes > 0 && ratio >= Config.MinCleanableDirtyRatio) && !tombstonesDue)
                return CompactionResult.Skipped(ratio, segments.Length);

            // Segments rolled while this runs are not touched: the run ends where the closed segments ended at its start.
            var dirtyEnd = closed[^1].NextOffset;
            long removed = 0, tombstonesRemoved = 0;
            var passes = 0;
            var nextExpiry = long.MaxValue;
            var start = firstDirty;
            do
            {
                map.Clear();
                var mapEnd = BuildOffsetMap(map, closed, start, dirtyEnd);
                var cleanable = _segments.Where(s => s.BaseOffset < mapEnd && s.NextOffset <= dirtyEnd).ToArray();
                nextExpiry = Clean(cleanable, map, mapEnd, now, ref removed, ref tombstonesRemoved);

                Interlocked.Exchange(ref _cleanerCheckpoint, mapEnd);
                WriteCleanerCheckpoint(mapEnd);
                closed = _segments.Where(s => s.NextOffset <= dirtyEnd).ToArray();
                start = mapEnd;
                passes++;
            }
            while (start < dirtyEnd);

            _nextTombstoneExpiry = nextExpiry; // the last pass cleaned every closed segment
            return new CompactionResult(true, ratio, segments.Length, _segments.Length, removed, tombstonesRemoved, passes);
        }
        finally
        {
            _maintenance.Release();
        }
    }

    /// <summary>
    /// Maps the latest offset of every key from <paramref name="start"/> on, until <paramref name="end"/> or until the map is
    /// full. Returns the first offset not mapped: <paramref name="end"/>, or the record whose key did not fit.
    /// </summary>
    private static long BuildOffsetMap(OffsetMap map, LogSegment[] closed, long start, long end)
    {
        foreach (var segment in closed)
        {
            if (segment.NextOffset <= start || segment.BaseOffset >= end)
                continue;
            foreach (var (header, position) in segment.BatchHeaders())
            {
                if (header.LastOffset < start)
                    continue;
                foreach (var record in segment.ReadBatch(position, header))
                {
                    if (record.Offset < start || record.Key is null)
                        continue;
                    if (!map.Put(record.Key, record.Offset))
                        return record.Offset;
                }
            }
        }

        return end;
    }

    /// <summary>
    /// Rewrites <paramref name="cleanable"/> (a prefix of the closed segments) without the records the map makes obsolete and
    /// without expired tombstones. Returns when the next kept tombstone expires.
    /// </summary>
    /// <remarks>
    /// An expired tombstone is removed only below <paramref name="mapEnd"/>. There, every older record of its key has been
    /// removed (in this pass or an earlier one), so the delete cannot be undone by an older value showing again. A tombstone
    /// past the mapped range is kept until a later pass maps it.
    /// </remarks>
    private long Clean(LogSegment[] cleanable, OffsetMap map, long mapEnd, long now, ref long removed, ref long tombstonesRemoved)
    {
        var nextExpiry = long.MaxValue;
        foreach (var group in Groups(cleanable))
        {
            using var writer = new SegmentWriter(Directory, group[0].BaseOffset, Config.IndexIntervalBytes);
            foreach (var segment in group)
            {
                foreach (var (header, position) in segment.BatchHeaders())
                {
                    var survivors = new List<LogRecord>(header.RecordCount);
                    foreach (var record in segment.ReadBatch(position, header))
                    {
                        // Obsolete: a later record of the same key is in the mapped range. Records past that range are kept.
                        if (record.Key is not null && map.TryGet(record.Key, out var newest) && record.Offset < newest)
                        {
                            removed++;
                            continue;
                        }

                        if (record.IsTombstone)
                        {
                            var expiry = SaturatingAdd(header.MaxTimestamp, Config.DeleteRetentionMs);
                            if (now >= expiry && record.Offset < mapEnd)
                            {
                                removed++;
                                tombstonesRemoved++;
                                continue;
                            }

                            nextExpiry = Math.Min(nextExpiry, expiry);
                        }

                        survivors.Add(record);
                    }

                    if (survivors.Count > 0)
                        writer.Append(survivors, header.Attributes);
                }
            }

            if (writer.IsEmpty)
            {
                writer.Abort();
                Remove(group);
            }
            else
            {
                writer.Complete(); // the cleaned files are complete, synced and renamed to *.swap
                SwapIn(group);
            }
        }

        return nextExpiry;
    }

    /// <summary>Consecutive closed segments whose total size fits one segment and whose offsets fit a 32-bit index delta.</summary>
    private IEnumerable<List<LogSegment>> Groups(LogSegment[] closed)
    {
        var group = new List<LogSegment>();
        long size = 0;
        foreach (var segment in closed)
        {
            var fits = group.Count == 0
                || (size + segment.Size <= Config.SegmentBytes && segment.NextOffset - group[0].BaseOffset <= int.MaxValue);
            if (!fits)
            {
                yield return group;
                group = [];
                size = 0;
            }

            group.Add(segment);
            size += segment.Size;
        }

        if (group.Count > 0)
            yield return group;
    }

    /// <summary>
    /// Replaces a group of closed segments with the cleaned segment waiting in *.swap files: retire the originals, rename
    /// them to *.deleted, give the swap files their final names, load the new segment, publish the new segment list, delete.
    /// A crash at any step is finished at open (see CompleteInterruptedOperations).
    /// </summary>
    private void SwapIn(List<LogSegment> group)
    {
        var baseOffset = group[0].BaseOffset;
        foreach (var segment in group)
            segment.Retire();
        foreach (var segment in group)
        {
            foreach (var path in LogFiles.SegmentPaths(Directory, segment.BaseOffset))
                LogFiles.Rename(path, path + LogFiles.DeletedSuffix);
        }

        foreach (var path in LogFiles.SegmentPaths(Directory, baseOffset))
            LogFiles.Rename(path + LogFiles.SwapSuffix, path);

        var cleaned = LogSegment.LoadClosed(Directory, baseOffset, Config, new RecoveryReport());
        lock (_segmentsLock)
        {
            var list = _segments.ToList();
            var at = list.IndexOf(group[0]);
            list.RemoveAll(group.Contains);
            list.Insert(at, cleaned);
            _segments = [.. list];
        }

        foreach (var segment in group)
        {
            foreach (var path in LogFiles.SegmentPaths(Directory, segment.BaseOffset))
                LogFiles.DeleteIfExists(path + LogFiles.DeletedSuffix);
        }
    }

    /// <summary>Removes closed segments from the log and deletes their files.</summary>
    private void Remove(List<LogSegment> doomed)
    {
        lock (_segmentsLock)
            _segments = [.. _segments.Where(s => !doomed.Contains(s))];

        foreach (var segment in doomed)
        {
            segment.Retire();
            foreach (var path in LogFiles.SegmentPaths(Directory, segment.BaseOffset))
                LogFiles.Rename(path, path + LogFiles.DeletedSuffix);
            foreach (var path in LogFiles.SegmentPaths(Directory, segment.BaseOffset))
                LogFiles.DeleteIfExists(path + LogFiles.DeletedSuffix);
        }
    }

    private static long SaturatingAdd(long a, long b) => b > 0 && a > long.MaxValue - b ? long.MaxValue : a + b;
}

/// <summary>
/// Writes a closed segment sequentially (for compaction) as *.cleaned files, with sealed indexes built by the same rule as
/// appends. <see cref="Complete"/> syncs them and renames them to *.swap.
/// </summary>
internal sealed class SegmentWriter : IDisposable
{
    private readonly string _directory;
    private readonly FileStream _log;
    private readonly MemoryIndexSink _sink;
    private readonly SegmentIndexer _indexer;
    private byte[] _buffer = new byte[64 * 1024];
    private int _position;
    private bool _done;

    public SegmentWriter(string directory, long baseOffset, int indexIntervalBytes)
    {
        _directory = directory;
        BaseOffset = baseOffset;
        _sink = new MemoryIndexSink(baseOffset);
        _indexer = new SegmentIndexer(indexIntervalBytes, _sink);
        _log = new FileStream(Cleaned(LogFiles.LogPath(directory, baseOffset)), FileMode.Create, FileAccess.Write, FileShare.Read | FileShare.Delete);
    }

    public long BaseOffset { get; }

    public bool IsEmpty => _position == 0;

    /// <summary>Writes the records as one batch with the batch attributes of the batch they came from.</summary>
    public void Append(IReadOnlyList<LogRecord> records, short attributes = 0)
    {
        var size = RecordBatch.SizeOf(records);
        if (_buffer.Length < size)
            _buffer = new byte[Math.Max(size, _buffer.Length * 2)];
        var header = RecordBatch.Write(_buffer, records, attributes);
        _indexer.OnBatch(header, _position);
        _log.Write(_buffer, 0, size);
        _position += size;
    }

    public void Complete()
    {
        _indexer.Seal();
        _log.Flush(flushToDisk: true);
        _log.Dispose();
        _sink.WriteSealed(Cleaned(LogFiles.IndexPath(_directory, BaseOffset)), Cleaned(LogFiles.TimeIndexPath(_directory, BaseOffset)), _position);

        // Index swap files first: once the log's swap file exists, recovery treats the swap as complete.
        LogFiles.Rename(Cleaned(LogFiles.IndexPath(_directory, BaseOffset)), LogFiles.IndexPath(_directory, BaseOffset) + LogFiles.SwapSuffix);
        LogFiles.Rename(Cleaned(LogFiles.TimeIndexPath(_directory, BaseOffset)), LogFiles.TimeIndexPath(_directory, BaseOffset) + LogFiles.SwapSuffix);
        LogFiles.Rename(Cleaned(LogFiles.LogPath(_directory, BaseOffset)), LogFiles.LogPath(_directory, BaseOffset) + LogFiles.SwapSuffix);
        _done = true;
    }

    public void Abort()
    {
        _log.Dispose();
        foreach (var path in LogFiles.SegmentPaths(_directory, BaseOffset))
            LogFiles.DeleteIfExists(Cleaned(path));
        _done = true;
    }

    public void Dispose()
    {
        if (!_done)
            Abort();
    }

    private static string Cleaned(string path) => path + LogFiles.CleanedSuffix;
}
