using System.Buffers.Binary;

namespace Crossdock.Messaging.Storage;

/// <summary>Where a scan of a segment stopped, and why.</summary>
internal readonly record struct ScanResult(int End, BatchCheck Stop, bool OffsetOutOfOrder, long NextOffset);

/// <summary>Collects records across segments during one read.</summary>
internal sealed class ReadAccumulator(int maxBytes)
{
    public int MaxBytes { get; } = maxBytes;

    public List<LogRecord> Records { get; } = [];

    public int Bytes { get; set; }

    public long BytesScanned { get; set; }

    public int IndexLookups { get; set; }

    public int SegmentsVisited { get; set; }

    public int StartPosition { get; set; } = -1;

    public long NextOffset { get; set; } = -1;

    public bool Full => Bytes >= MaxBytes;

    public ReadDiagnostics Diagnostics => new(SegmentsVisited, IndexLookups, BytesScanned, Math.Max(StartPosition, 0));
}

/// <summary>Counts the work of one timestamp lookup (see <see cref="TimeLookupDiagnostics"/>).</summary>
internal sealed class TimeLookupAccumulator
{
    public int SegmentsSkipped { get; set; }

    public int SegmentsSearched { get; set; }

    public int TimeIndexLookups { get; set; }

    public int OffsetIndexLookups { get; set; }

    public int BatchesScanned { get; set; }

    public long BytesScanned { get; set; }

    public TimeLookupDiagnostics Diagnostics => new(SegmentsSkipped, SegmentsSearched, TimeIndexLookups, OffsetIndexLookups, BatchesScanned, BytesScanned);
}

/// <summary>
/// One segment of a partition log: a file of record batches named by its base offset, with its offset and time indexes.
/// The active segment is preallocated to segment.bytes and mapped read-write; the writer copies each batch into the map and
/// the log publishes the new end afterwards. A closed segment is truncated to its data and mapped read-only.
/// Readers hold the segment's gate (shared) while they touch the maps; remapping and deleting take it exclusively.
/// </summary>
internal sealed class LogSegment
{
    private readonly ReaderWriterLockSlim _gate = new(LockRecursionPolicy.NoRecursion);
    private readonly IndexFile _index;
    private readonly IndexFile _timeIndex;
    private readonly SegmentIndexer _indexer;
    private MappedFile? _data;
    private int _size;
    private long _nextOffset;
    private long _firstTimestamp;
    private long _maxTimestamp;
    private long _rollBaseMs;
    private bool _retired;

    private LogSegment(string directory, long baseOffset, MappedFile? data, IndexFile index, IndexFile timeIndex, int indexIntervalBytes, bool active)
    {
        Directory = directory;
        BaseOffset = baseOffset;
        _data = data;
        _index = index;
        _timeIndex = timeIndex;
        _indexer = new SegmentIndexer(indexIntervalBytes, new MappedIndexSink(index, timeIndex));
        IsActive = active;
        _nextOffset = baseOffset;
        _firstTimestamp = long.MinValue;
        _maxTimestamp = long.MinValue;
    }

    public string Directory { get; }

    public long BaseOffset { get; }

    public bool IsActive { get; private set; }

    /// <summary>Bytes of batches in the segment.</summary>
    public int Size => Volatile.Read(ref _size);

    /// <summary>The offset after the segment's last record (the base offset when it is empty).</summary>
    public long NextOffset => Volatile.Read(ref _nextOffset);

    /// <summary>The first batch's base timestamp; <see cref="long.MinValue"/> when empty.</summary>
    public long FirstTimestamp => Volatile.Read(ref _firstTimestamp);

    /// <summary>The largest record timestamp; <see cref="long.MinValue"/> when empty.</summary>
    public long MaxTimestamp => Volatile.Read(ref _maxTimestamp);

    /// <summary>
    /// When segment.ms starts counting: the log clock at the first append to this segment. For a segment loaded from disk,
    /// its first record's timestamp. Producer timestamps far in the past therefore cause at most one early roll.
    /// </summary>
    public long RollBaseMs => _rollBaseMs;

    public bool IsEmpty => Size == 0;

    public string LogPath => LogFiles.LogPath(Directory, BaseOffset);

    public string IndexPath => LogFiles.IndexPath(Directory, BaseOffset);

    public string TimeIndexPath => LogFiles.TimeIndexPath(Directory, BaseOffset);

    public int IndexEntryCount => _index.Count;

    public int TimeIndexEntryCount => _timeIndex.Count;

    /// <summary>Space left in the preallocated file of the active segment.</summary>
    public int Remaining => _data is null ? 0 : _data.Length - _size;

    // ---- Creating and loading ----

    /// <summary>Creates a new, empty active segment: every file preallocated and mapped once.</summary>
    public static LogSegment CreateActive(string directory, long baseOffset, LogConfig config)
    {
        foreach (var path in LogFiles.SegmentPaths(directory, baseOffset))
            LogFiles.DeleteIfExists(path);

        var data = MappedFile.Open(LogFiles.LogPath(directory, baseOffset), config.SegmentBytes, writable: true);
        var index = IndexFile.OpenActive(LogFiles.IndexPath(directory, baseOffset), IndexKind.Offset, baseOffset, config.IndexCapacity, out _, out _);
        var timeIndex = IndexFile.OpenActive(LogFiles.TimeIndexPath(directory, baseOffset), IndexKind.Time, baseOffset, config.IndexCapacity, out _, out _);
        return new LogSegment(directory, baseOffset, data, index, timeIndex, config.IndexIntervalBytes, active: true);
    }

    /// <summary>
    /// Opens the last segment of a log as the active one. After a clean shutdown (marker present, indexes sealed with a
    /// matching checksum) recovery starts at the last index checkpoint; otherwise it is a full recovery from the start of
    /// the segment, regenerating the indexes. Either way it checks batch by batch (length, magic, CRC32C, contiguous
    /// offsets), stops at the first bad or all-zero batch, and zeroes everything after that point.
    /// </summary>
    public static LogSegment LoadActive(string directory, long baseOffset, LogConfig config, bool cleanShutdown, RecoveryReport report)
    {
        var logPath = LogFiles.LogPath(directory, baseOffset);
        var existingLength = new FileInfo(logPath).Length;
        var capacity = (int)Math.Max(config.SegmentBytes, existingLength);

        var data = MappedFile.Open(logPath, capacity, writable: true);
        var indexCapacity = Math.Max(config.IndexCapacity, capacity / Math.Max(config.IndexIntervalBytes, 1) + 2);
        indexCapacity = Math.Min(indexCapacity, capacity / RecordBatch.MinBatchSize + 2);
        var index = IndexFile.OpenActive(LogFiles.IndexPath(directory, baseOffset), IndexKind.Offset, baseOffset, indexCapacity, out var indexState, out _);
        var timeIndex = IndexFile.OpenActive(LogFiles.TimeIndexPath(directory, baseOffset), IndexKind.Time, baseOffset, indexCapacity, out var timeState, out _);
        var segment = new LogSegment(directory, baseOffset, data, index, timeIndex, config.IndexIntervalBytes, active: true);
        segment.Recover(cleanShutdown, indexState, timeState, report);
        return segment;
    }

    /// <summary>
    /// Opens a closed segment read-only. Its indexes must be sealed with a matching checksum and length; otherwise they are
    /// rebuilt from the segment.
    /// </summary>
    public static LogSegment LoadClosed(string directory, long baseOffset, LogConfig config, RecoveryReport report)
    {
        var logPath = LogFiles.LogPath(directory, baseOffset);
        var length = (int)new FileInfo(logPath).Length;

        var index = IndexFile.OpenSealed(LogFiles.IndexPath(directory, baseOffset), IndexKind.Offset, baseOffset, length);
        var timeIndex = IndexFile.OpenSealed(LogFiles.TimeIndexPath(directory, baseOffset), IndexKind.Time, baseOffset, length);
        if (index is null || timeIndex is null)
        {
            index?.Dispose();
            timeIndex?.Dispose();
            length = RebuildClosedIndexes(directory, baseOffset, config.IndexIntervalBytes, length, report);
            index = IndexFile.OpenSealed(LogFiles.IndexPath(directory, baseOffset), IndexKind.Offset, baseOffset, length)!;
            timeIndex = IndexFile.OpenSealed(LogFiles.TimeIndexPath(directory, baseOffset), IndexKind.Time, baseOffset, length)!;
        }

        var data = length > 0 ? MappedFile.Open(logPath, length, writable: false) : null;
        var segment = new LogSegment(directory, baseOffset, data, index, timeIndex, config.IndexIntervalBytes, active: false);
        segment.LoadClosedState(length);
        return segment;
    }

    /// <summary>Scans a closed segment and writes sealed indexes for it. Returns the segment's length afterwards.</summary>
    private static int RebuildClosedIndexes(string directory, long baseOffset, int indexIntervalBytes, int length, RecoveryReport report)
    {
        var logPath = LogFiles.LogPath(directory, baseOffset);
        var sink = new MemoryIndexSink(baseOffset);
        var indexer = new SegmentIndexer(indexIntervalBytes, sink);
        if (length > 0)
        {
            ScanResult scan;
            using (var data = MappedFile.Open(logPath, length, writable: false))
                scan = Scan(data.Span, 0, baseOffset, strict: false, indexer);

            if (scan.Stop == BatchCheck.Zero && scan.End < length)
            {
                // A zero tail (a roll that did not finish truncating): the file is not mapped now, so it can be truncated.
                MappedFile.SetFileLength(logPath, scan.End);
                length = scan.End;
            }
            else if (scan.End < length)
            {
                report.CorruptClosedSegments.Add((baseOffset, scan.End, scan.Stop));
            }
        }

        indexer.Seal();
        sink.WriteSealed(LogFiles.IndexPath(directory, baseOffset), LogFiles.TimeIndexPath(directory, baseOffset), length);
        report.RebuiltIndexes.Add(baseOffset);
        return length;
    }

    private void LoadClosedState(int length)
    {
        _size = length;
        if (length == 0 || _data is null)
            return;

        var span = _data.Span;
        var first = RecordBatch.ReadHeader(span);
        _firstTimestamp = first.BaseTimestamp;
        if (_timeIndex.Count > 0)
            _maxTimestamp = _timeIndex.TimeEntry(_timeIndex.Count - 1).Timestamp;

        // The last batch: walk the headers from the last offset index entry (at most one index interval).
        var position = _index.Count > 0 ? _index.OffsetEntry(_index.Count - 1).Position : 0;
        var next = BaseOffset;
        while (position + RecordBatch.HeaderSize <= length)
        {
            var header = RecordBatch.ReadHeader(span[position..]);
            if (header.BatchLength < RecordBatch.HeaderSize - RecordBatch.LogOverhead || position + header.TotalSize > length)
                break;
            next = header.NextOffset;
            if (_timeIndex.Count == 0)
                _maxTimestamp = Math.Max(_maxTimestamp, header.MaxTimestamp);
            position += header.TotalSize;
        }

        _nextOffset = next;
    }

    private void Recover(bool cleanShutdown, IndexState indexState, IndexState timeState, RecoveryReport report)
    {
        var span = _data!.Span;
        int start;
        if (indexState == IndexState.Invalid || timeState == IndexState.Invalid)
        {
            // The index files are missing or damaged: rebuild both while validating the whole segment.
            _index.TruncateTo(0);
            _timeIndex.TruncateTo(0);
            report.RebuiltIndexes.Add(BaseOffset);
            start = 0;
        }
        else if (cleanShutdown && indexState == IndexState.Sealed && timeState == IndexState.Sealed)
        {
            // Clean shutdown, checksummed indexes: resume at the last index checkpoint and validate from there to the end.
            start = CheckpointOfTrustedIndex();
        }
        else
        {
            // No clean-shutdown marker: full recovery. Without an fsync, the OS may have written pages out of order, so no
            // part of the active segment is trusted; every batch is validated and the indexes are regenerated as it goes.
            _index.TruncateTo(0);
            _timeIndex.TruncateTo(0);
            start = 0;
        }

        if (start > 0)
            _indexer.ForceNextEntry();
        _indexer.LastTimeEntryTimestamp = _timeIndex.Count > 0 ? _timeIndex.TimeEntry(_timeIndex.Count - 1).Timestamp : long.MinValue;
        _indexer.MaxTimestamp = _indexer.LastTimeEntryTimestamp;
        _indexer.OffsetOfMaxTimestamp = _timeIndex.Count > 0 ? _timeIndex.TimeEntry(_timeIndex.Count - 1).Offset : BaseOffset;

        var expected = start == 0 ? BaseOffset : RecordBatch.ReadHeader(span[start..]).BaseOffset;
        var scan = Scan(span, start, expected, strict: true, _indexer);

        if (scan.Stop != BatchCheck.Zero || scan.OffsetOutOfOrder)
        {
            // A torn or corrupt tail: zero everything after the last good batch, so no stale bytes can be read as data later.
            var tail = span[scan.End..];
            var last = tail.LastIndexOfAnyExcept((byte)0);
            if (last >= 0)
            {
                tail[..(last + 1)].Clear();
                report.TruncatedBytes += last + 1;
            }

            report.ActiveStop = scan.OffsetOutOfOrder ? "offset out of order" : scan.Stop.ToString();
        }

        _size = scan.End;
        _nextOffset = scan.NextOffset;
        _maxTimestamp = _indexer.MaxTimestamp;
        if (scan.End > 0)
            _firstTimestamp = _rollBaseMs = RecordBatch.ReadHeader(span).BaseTimestamp;

        _index.Unseal();
        _timeIndex.Unseal();
        report.ActiveSegmentEnd = scan.End;
        report.ScannedFromPosition = start;
    }

    /// <summary>After a clean shutdown: resume at the last offset index entry (its batch is validated again by the scan).</summary>
    private int CheckpointOfTrustedIndex()
    {
        if (_index.Count == 0)
        {
            _timeIndex.TruncateTo(0);
            return 0;
        }

        var (offset, position) = _index.OffsetEntry(_index.Count - 1);
        DropFrom(_index.Count - 1, offset);
        return position;
    }

    /// <summary>Drops offset entries from <paramref name="entry"/> on, and time entries at or after <paramref name="offset"/> or out of order.</summary>
    private void DropFrom(int entry, long offset)
    {
        _index.TruncateTo(entry);
        var keep = 0;
        var previousTimestamp = long.MinValue;
        var previousOffset = long.MinValue;
        for (; keep < _timeIndex.Count; keep++)
        {
            var (timestamp, entryOffset) = _timeIndex.TimeEntry(keep);
            if (entryOffset >= offset || timestamp <= previousTimestamp || entryOffset < previousOffset || entryOffset < BaseOffset)
                break;
            previousTimestamp = timestamp;
            previousOffset = entryOffset;
        }

        _timeIndex.TruncateTo(keep);
    }

    /// <summary>
    /// Walks valid batches from <paramref name="start"/>. Strict: each base offset must be exactly the expected next offset
    /// (the active segment). Otherwise offsets must only increase (a compacted segment has gaps).
    /// </summary>
    public static ScanResult Scan(ReadOnlySpan<byte> data, int start, long expectedOffset, bool strict, SegmentIndexer? indexer)
    {
        var position = start;
        var next = expectedOffset;
        while (true)
        {
            var check = RecordBatch.Check(data[position..], out var header);
            if (check != BatchCheck.Valid)
                return new ScanResult(position, check, false, next);
            if (strict ? header.BaseOffset != next : header.BaseOffset < next)
                return new ScanResult(position, BatchCheck.Valid, true, next);

            indexer?.OnBatch(header, position);
            position += header.TotalSize;
            next = header.NextOffset;
        }
    }

    // ---- Writing (active segment, single writer) ----

    /// <summary>Whether a batch of <paramref name="batchSize"/> bytes needs a new segment first.</summary>
    public bool NeedsRoll(int batchSize) =>
        batchSize > Remaining || _index.IsFull || _timeIndex.Count >= _timeIndex.Capacity - 1;

    /// <summary>The free part of the map, where the next batch is encoded.</summary>
    public Span<byte> WritableTail => _data!.Span[_size..];

    /// <summary>Records a batch the writer has just copied into <see cref="WritableTail"/>: indexes, size and timestamps.</summary>
    public void CommitBatch(in BatchHeader header, long nowMs)
    {
        var position = _size;
        if (position == 0)
        {
            Volatile.Write(ref _firstTimestamp, header.BaseTimestamp);
            _rollBaseMs = nowMs;
        }

        _indexer.OnBatch(header, position);
        Volatile.Write(ref _maxTimestamp, _indexer.MaxTimestamp);
        Volatile.Write(ref _size, position + header.TotalSize);
        Volatile.Write(ref _nextOffset, header.NextOffset);
    }

    /// <summary>Forces the active segment's data to stable storage.</summary>
    public void Flush() => _data?.Flush();

    /// <summary>
    /// Closes the active segment: final time index entry, flush, then (with the gate held, so no reader uses a map)
    /// unmap, truncate the file to its data, and map it again read-only. The indexes are sealed and truncated the same way.
    /// </summary>
    public void Roll()
    {
        _indexer.Seal();
        _data!.Flush();
        _index.Flush();
        _timeIndex.Flush();

        _gate.EnterWriteLock();
        try
        {
            var size = _size;
            _data.Dispose();
            MappedFile.SetFileLength(LogPath, size);
            _data = size > 0 ? MappedFile.Open(LogPath, size, writable: false) : null;
            _index.SealAndTruncate(size);
            _timeIndex.SealAndTruncate(size);
            IsActive = false;
        }
        finally
        {
            _gate.ExitWriteLock();
        }
    }

    /// <summary>Clean shutdown of the active segment: flush and seal its indexes in place (the files keep their size).</summary>
    public void CloseCleanly()
    {
        _gate.EnterWriteLock();
        try
        {
            if (_retired)
                return;
            _data?.Flush();
            if (IsActive)
            {
                _index.SealInPlace(_size);
                _timeIndex.SealInPlace(_size);
            }

            DisposeFiles();
        }
        finally
        {
            _gate.ExitWriteLock();
        }
    }

    /// <summary>Stops all use of the segment: waits for readers, then unmaps and closes its files. Readers that come later retry.</summary>
    public void Retire()
    {
        _gate.EnterWriteLock();
        try
        {
            DisposeFiles();
        }
        finally
        {
            _gate.ExitWriteLock();
        }
    }

    private void DisposeFiles()
    {
        _retired = true;
        _data?.Dispose();
        _data = null;
        _index.Dispose();
        _timeIndex.Dispose();
    }

    // ---- Reading (any thread, gate held shared) ----

    /// <summary>Enters the gate for reading. False when the segment was retired: the caller must look up the segments again.</summary>
    public bool TryEnterRead()
    {
        _gate.EnterReadLock();
        if (!_retired)
            return true;
        _gate.ExitReadLock();
        return false;
    }

    public void ExitRead() => _gate.ExitReadLock();

    /// <summary>The batches of this segment whose bytes the caller holds the gate for.</summary>
    public ReadOnlySpan<byte> Data => _data is null ? default : _data.Span;

    /// <summary>The position of the last offset index entry at or before <paramref name="offset"/> (0 when there is none).</summary>
    public int LookupPosition(long offset)
    {
        var low = 0;
        var high = _index.Count - 1;
        var position = 0;
        while (low <= high)
        {
            var mid = (low + high) >>> 1;
            var entry = _index.OffsetEntry(mid);
            if (entry.Offset <= offset)
            {
                position = entry.Position;
                low = mid + 1;
            }
            else
            {
                high = mid - 1;
            }
        }

        return position;
    }

    /// <summary>
    /// Adds records at or after <paramref name="target"/> from batches below <paramref name="limit"/> to the accumulator,
    /// starting at the offset index entry for the target. Returns true when the accumulator is full.
    /// </summary>
    public bool ReadInto(long target, int limit, ReadAccumulator accumulator)
    {
        accumulator.SegmentsVisited++;
        if (limit <= 0 || _data is null)
            return false;

        var data = _data.Span[..limit];
        var position = 0;
        if (_index.Count > 0)
        {
            position = LookupPosition(target);
            accumulator.IndexLookups++;
        }

        if (accumulator.StartPosition < 0)
            accumulator.StartPosition = position;

        while (position < limit)
        {
            if (limit - position < RecordBatch.HeaderSize)
                throw Corrupt(position, "a truncated batch header");
            var header = RecordBatch.ReadHeader(data[position..]);
            if (header.BatchLength < RecordBatch.HeaderSize - RecordBatch.LogOverhead || position + (long)header.TotalSize > limit)
                throw Corrupt(position, "a bad batch length");

            var size = header.TotalSize;
            if (header.LastOffset < target)
            {
                accumulator.BytesScanned += size;
                position += size;
                continue;
            }

            if (accumulator.Bytes > 0 && accumulator.Bytes + size > accumulator.MaxBytes)
                return true;

            var batch = data.Slice(position, size);
            if (RecordBatch.Check(batch, out _) != BatchCheck.Valid)
                throw Corrupt(position, "a bad CRC32C");

            RecordBatch.ReadRecords(batch, header, target, accumulator.Records);
            accumulator.BytesScanned += size;
            accumulator.Bytes += size;
            accumulator.NextOffset = header.NextOffset;
            position += size;
            if (accumulator.Full)
                return true;
        }

        return false;
    }

    /// <summary>
    /// The first offset in this segment (below <paramref name="limit"/>) whose record timestamp is at or after
    /// <paramref name="timestamp"/>, found through the time index; null when there is none.
    /// </summary>
    public long? FindOffsetByTimestamp(long timestamp, int limit) => FindOffsetByTimestamp(timestamp, limit, new TimeLookupAccumulator());

    /// <summary>As <see cref="FindOffsetByTimestamp(long, int)"/>, counting the work in <paramref name="work"/>.</summary>
    public long? FindOffsetByTimestamp(long timestamp, int limit, TimeLookupAccumulator work)
    {
        work.SegmentsSearched++;
        if (limit <= 0 || _data is null)
            return null;

        var startOffset = BaseOffset;
        var low = 0;
        var high = _timeIndex.Count - 1;
        while (low <= high)
        {
            var mid = (low + high) >>> 1;
            var entry = _timeIndex.TimeEntry(mid);
            if (entry.Timestamp < timestamp)
            {
                startOffset = entry.Offset;
                low = mid + 1;
            }
            else
            {
                high = mid - 1;
            }
        }

        if (_timeIndex.Count > 0)
            work.TimeIndexLookups++;

        var data = _data.Span[..limit];
        var position = LookupPosition(startOffset);
        if (_index.Count > 0)
            work.OffsetIndexLookups++;
        if (position >= limit)
            position = 0; // the entry is for a batch appended after this read began
        var records = new List<LogRecord>();
        while (position + RecordBatch.HeaderSize <= limit)
        {
            var header = RecordBatch.ReadHeader(data[position..]);
            if (header.BatchLength < RecordBatch.HeaderSize - RecordBatch.LogOverhead || position + (long)header.TotalSize > limit)
                throw Corrupt(position, "a bad batch length");
            work.BatchesScanned++;
            work.BytesScanned += header.TotalSize;
            if (header.MaxTimestamp >= timestamp)
            {
                var batch = data.Slice(position, header.TotalSize);
                if (RecordBatch.Check(batch, out _) != BatchCheck.Valid)
                    throw Corrupt(position, "a bad CRC32C");
                RecordBatch.ReadRecords(batch, header, long.MinValue, records);
                return records.First(r => r.Timestamp >= timestamp).Offset;
            }

            position += header.TotalSize;
        }

        return null;
    }

    /// <summary>Every valid batch header in the segment, in order (used by compaction).</summary>
    public IEnumerable<(BatchHeader Header, int Position)> BatchHeaders()
    {
        var position = 0;
        var size = Size;
        while (position + RecordBatch.HeaderSize <= size)
        {
            var header = ReadHeaderAt(position);
            if (header.BatchLength < RecordBatch.HeaderSize - RecordBatch.LogOverhead || position + (long)header.TotalSize > size)
                throw Corrupt(position, "a bad batch length");
            yield return (header, position);
            position += header.TotalSize;
        }
    }

    private BatchHeader ReadHeaderAt(int position) => RecordBatch.ReadHeader(_data!.Span[position..]);

    /// <summary>The records of the batch at <paramref name="position"/>, checked against its CRC32C.</summary>
    public List<LogRecord> ReadBatch(int position, in BatchHeader header)
    {
        var batch = _data!.Span.Slice(position, header.TotalSize);
        if (RecordBatch.Check(batch, out _) != BatchCheck.Valid)
            throw Corrupt(position, "a bad CRC32C");
        var records = new List<LogRecord>(header.RecordCount);
        RecordBatch.ReadRecords(batch, header, long.MinValue, records);
        return records;
    }

    private LogCorruptionException Corrupt(int position, string what) =>
        new($"Segment {LogFiles.Name(BaseOffset)} has {what} at position {position}.");

    /// <summary>For tests: the raw base offset stored at a position.</summary>
    internal long BaseOffsetAt(int position) => BinaryPrimitives.ReadInt64BigEndian(_data!.Span[position..]);
}

/// <summary>What opening a log found and repaired.</summary>
internal sealed class RecoveryReport
{
    public bool CleanShutdown { get; set; }

    /// <summary>Segments whose index files were rebuilt from their data.</summary>
    public List<long> RebuiltIndexes { get; } = [];

    /// <summary>Closed segments with a bad batch before their end: (base offset, position, reason). Reads past it fail.</summary>
    public List<(long BaseOffset, int Position, BatchCheck Reason)> CorruptClosedSegments { get; } = [];

    /// <summary>Non-zero bytes after the last valid batch of the active segment that recovery zeroed.</summary>
    public long TruncatedBytes { get; set; }

    /// <summary>Why the scan of the active segment stopped when it was not at the zero tail; null when it ended cleanly.</summary>
    public string? ActiveStop { get; set; }

    /// <summary>Where the scan of the active segment started (an index checkpoint) and ended.</summary>
    public int ScannedFromPosition { get; set; }

    public int ActiveSegmentEnd { get; set; }

    /// <summary>Compaction swaps finished at open.</summary>
    public int CompletedSwaps { get; set; }
}
