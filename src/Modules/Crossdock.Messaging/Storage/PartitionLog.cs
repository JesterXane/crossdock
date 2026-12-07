using System.Buffers.Binary;
using Crossdock.Contracts;

namespace Crossdock.Messaging.Storage;

/// <summary>
/// One partition's log: an ordered list of segments, the last one active. One writer appends at a time; any number of
/// readers read without locks below the published log end. Retention and compaction (see PartitionLog.Cleaning.cs) only
/// touch closed segments.
/// </summary>
/// <remarks>
/// Publish point: the writer encodes a batch straight into the active segment's map, updates the indexes, then publishes a
/// new <see cref="LogEnd"/> with a volatile write (a release barrier). Readers take the published end with a volatile read
/// and never look past it, so they never see a half-written batch.
/// </remarks>
internal sealed partial class PartitionLog : IDisposable
{
    private readonly Lock _appendLock = new();
    private readonly Lock _segmentsLock = new();
    private readonly SemaphoreSlim _maintenance = new(1, 1);
    private readonly TimeProvider _time;
    private readonly FileStream _lockFile;
    private ITimer? _flushTimer;
    private volatile LogConfig _config;
    private long _sealedEndOffset = -1;
    private volatile LogSegment[] _segments;
    private volatile LogEnd _end;
    private long _flushedOffset;
    private long _flushCount;
    private long _unflushedMessages;
    private long _lastFlushMs;
    private bool _disposed;

    /// <summary>The published end: the active segment, the bytes readers may read in it, and the next offset.</summary>
    private sealed record LogEnd(LogSegment Active, int Position, long NextOffset);

    private PartitionLog(string directory, LogConfig config, TimeProvider time, FileStream lockFile, LogSegment[] segments, RecoveryReport report)
    {
        Directory = directory;
        _config = config;
        _time = time;
        _lockFile = lockFile;
        _segments = segments;
        var active = segments[^1];
        _end = new LogEnd(active, active.Size, active.NextOffset);
        _flushedOffset = active.NextOffset;
        _lastFlushMs = NowMs();
        Recovery = report;
        _cleanerCheckpoint = ReadCleanerCheckpoint();
        _flushTimer = CreateFlushTimer(config);
    }

    public string Directory { get; }

    /// <summary>The configuration in force. <see cref="Reconfigure"/> replaces it while the log is open.</summary>
    public LogConfig Config => _config;

    /// <summary>
    /// The end offset the log was sealed at, or null while it takes appends. A sealed log refuses every append with
    /// <see cref="AppendErrorCode.Sealed"/>; its records stay readable.
    /// </summary>
    public long? SealedEndOffset
    {
        get
        {
            var end = Interlocked.Read(ref _sealedEndOffset);
            return end < 0 ? null : end;
        }
    }

    /// <summary>What opening the log found and repaired.</summary>
    public RecoveryReport Recovery { get; }

    /// <summary>The first offset still in the log (older segments were deleted by retention).</summary>
    public long LogStartOffset => _segments[0].BaseOffset;

    /// <summary>The offset the next appended record will get.</summary>
    public long LogEndOffset => _end.NextOffset;

    /// <summary>Every offset below this has been forced to stable storage by this process.</summary>
    public long FlushedOffset => Interlocked.Read(ref _flushedOffset);

    /// <summary>How many times the active segment has been forced to disk.</summary>
    public long FlushCount => Interlocked.Read(ref _flushCount);

    public IReadOnlyList<LogSegment> Segments => _segments;

    public LogSegment ActiveSegment => _end.Active;

    /// <summary>Bytes of batches in all segments.</summary>
    public long Size => _segments.Sum(s => (long)s.Size);

    /// <summary>
    /// Opens (or creates) the log in <paramref name="directory"/>. Finishes or undoes any interrupted compaction or
    /// deletion, loads closed segments (rebuilding bad indexes) and recovers the active segment: from its last index checkpoint
    /// after a clean shutdown, in full (every batch, indexes regenerated) when the clean-shutdown marker is missing. Every
    /// time decision of the log (record timestamps, segment rolls, periodic flushes) uses <paramref name="time"/>.
    /// </summary>
    public static PartitionLog Open(string directory, LogConfig config, TimeProvider time)
    {
        ArgumentNullException.ThrowIfNull(time);
        var problems = config.Validate();
        if (problems.Count > 0)
            throw new ArgumentException(string.Join(" ", problems), nameof(config));

        System.IO.Directory.CreateDirectory(directory);
        var lockFile = new FileStream(Path.Combine(directory, LogFiles.LockFile), FileMode.OpenOrCreate, FileAccess.ReadWrite, FileShare.None);
        var segments = new List<LogSegment>();
        try
        {
            var report = new RecoveryReport();
            CompleteInterruptedOperations(directory, report);

            var marker = Path.Combine(directory, LogFiles.CleanShutdownMarker);
            report.CleanShutdown = File.Exists(marker);
            LogFiles.DeleteIfExists(marker); // from now on, a crash leaves no marker

            var baseOffsets = System.IO.Directory.EnumerateFiles(directory, "*" + LogFiles.LogExtension)
                .Select(p => LogFiles.TryParseBaseOffset(p, LogFiles.LogExtension, out var b) ? b : -1)
                .Where(b => b >= 0)
                .Order()
                .ToList();

            if (baseOffsets.Count == 0)
            {
                segments.Add(LogSegment.CreateActive(directory, 0, config));
            }
            else
            {
                foreach (var baseOffset in baseOffsets.Take(baseOffsets.Count - 1))
                    segments.Add(LogSegment.LoadClosed(directory, baseOffset, config, report));
                segments.Add(LogSegment.LoadActive(directory, baseOffsets[^1], config, report.CleanShutdown, report));
            }

            return new PartitionLog(directory, config, time, lockFile, [.. segments], report);
        }
        catch
        {
            foreach (var segment in segments)
                segment.Retire();
            lockFile.Dispose();
            throw;
        }
    }

    // ---- Append ----

    /// <summary>
    /// Appends the records as one batch and returns their offsets. With the default fsync policy the append is acknowledged
    /// once it is in the page cache (it survives a process crash); <see cref="FsyncPolicy.BeforeAcknowledgement"/> forces it
    /// to disk first. <paramref name="attributes"/> are the batch attributes (0, or <see cref="RecordBatch.PointerBatch"/>).
    /// </summary>
    public Result<AppendResult, AppendError> Append(IReadOnlyList<AppendRecord> records, short attributes = 0)
    {
        if (records.Count == 0)
            return Fail(AppendErrorCode.Empty, "A batch needs at least one record.");
        if (Config.Compacts && records.Any(r => r.Key is null))
            return Fail(AppendErrorCode.KeyRequired, "Every record of a compacted log needs a key.");

        lock (_appendLock)
        {
            ObjectDisposedException.ThrowIf(_disposed, this);
            if (Interlocked.Read(ref _sealedEndOffset) >= 0)
                return Fail(AppendErrorCode.Sealed, $"The log was sealed at offset {_sealedEndOffset}; it takes no more appends.");
            var now = NowMs();
            var baseOffset = _end.NextOffset;
            var batch = new LogRecord[records.Count];
            for (var i = 0; i < records.Count; i++)
            {
                var r = records[i];
                batch[i] = new LogRecord(baseOffset + i, r.Timestamp ?? now, r.Key, r.Value, r.Headers ?? [], r.Attributes, attributes);
            }

            var size = RecordBatch.SizeOf(batch);
            if (size > Config.SegmentBytes)
                return Fail(AppendErrorCode.BatchTooLarge, $"The batch is {size} bytes; a segment holds {Config.SegmentBytes}.");

            var active = _end.Active;
            if (!active.IsEmpty && (active.NeedsRoll(size) || now - active.RollBaseMs >= Config.SegmentMs))
                active = RollLocked();

            var header = RecordBatch.Write(active.WritableTail, batch, attributes);
            active.CommitBatch(header, now);
            MaybeFlushLocked(records.Count, now, header.NextOffset);

            // The publish point: readers see the batch only after this volatile write.
            _end = new LogEnd(active, active.Size, header.NextOffset);
            return Result<AppendResult, AppendError>.Success(new AppendResult(baseOffset, header.LastOffset, header.TotalSize, header.NextOffset));
        }

        static Result<AppendResult, AppendError> Fail(AppendErrorCode code, string message) =>
            Result<AppendResult, AppendError>.Failure(new AppendError(code, message));
    }

    /// <summary>Closes the active segment and starts a new one. False when the active segment is empty.</summary>
    public bool Roll()
    {
        lock (_appendLock)
        {
            ObjectDisposedException.ThrowIf(_disposed, this);
            if (_end.Active.IsEmpty)
                return false;
            RollLocked();
            return true;
        }
    }

    /// <summary>Forces the active segment to disk now.</summary>
    public void Flush()
    {
        lock (_appendLock)
        {
            ObjectDisposedException.ThrowIf(_disposed, this);
            FlushLocked(_end.NextOffset);
        }
    }

    /// <summary>
    /// Seals the log: from now on every append is refused, so the returned end offset is final. A non-empty active segment
    /// is rolled first, so all records sit in closed segments that retention can delete. Sealing a sealed log returns its
    /// end offset again.
    /// </summary>
    public long Seal()
    {
        lock (_appendLock)
        {
            ObjectDisposedException.ThrowIf(_disposed, this);
            if (Interlocked.Read(ref _sealedEndOffset) is >= 0 and var sealedAt)
                return sealedAt;
            if (!_end.Active.IsEmpty)
                RollLocked();
            var end = _end.NextOffset;
            Interlocked.Exchange(ref _sealedEndOffset, end);
            return end;
        }
    }

    /// <summary>Undoes <see cref="Seal"/> when the seal could not be recorded. Nothing was appended while it was sealed.</summary>
    public void Unseal()
    {
        lock (_appendLock)
        {
            ObjectDisposedException.ThrowIf(_disposed, this);
            Interlocked.Exchange(ref _sealedEndOffset, -1);
        }
    }

    /// <summary>
    /// Replaces the configuration of the open log. Segments already created keep their size and index capacity; new
    /// segments, retention, compaction and the fsync policy use the new configuration from now on.
    /// </summary>
    public void Reconfigure(LogConfig config)
    {
        var problems = config.Validate();
        if (problems.Count > 0)
            throw new ArgumentException(string.Join(" ", problems), nameof(config));

        _maintenance.Wait();
        try
        {
            lock (_appendLock)
            {
                ObjectDisposedException.ThrowIf(_disposed, this);
                FlushLocked(_end.NextOffset); // what was appended under the old fsync policy is on disk before the new one applies
                _config = config;
                _flushTimer?.Dispose();
                _flushTimer = CreateFlushTimer(config);
            }
        }
        finally
        {
            _maintenance.Release();
        }
    }

    /// <summary>The periodic flush, on the log's <see cref="TimeProvider"/> (a simulated clock drives it too).</summary>
    private ITimer? CreateFlushTimer(LogConfig config) =>
        config.FsyncPolicy is FsyncPolicy.Periodic { IntervalMs: { } intervalMs }
            ? _time.CreateTimer(_ => FlushIfDue(), null, TimeSpan.FromMilliseconds(intervalMs), TimeSpan.FromMilliseconds(intervalMs))
            : null;

    private LogSegment RollLocked()
    {
        var end = _end;
        end.Active.Roll(); // flushes, then truncates and remaps the old segment read-only
        Interlocked.Increment(ref _flushCount);
        Interlocked.Exchange(ref _flushedOffset, end.NextOffset);
        _unflushedMessages = 0;

        var next = LogSegment.CreateActive(Directory, end.NextOffset, Config);
        lock (_segmentsLock)
            _segments = [.. _segments, next];
        _end = new LogEnd(next, 0, end.NextOffset);
        return next;
    }

    private void MaybeFlushLocked(int appended, long now, long nextOffset)
    {
        _unflushedMessages += appended;
        var due = Config.FsyncPolicy switch
        {
            FsyncPolicy.OnAcknowledgement => true,
            // Whichever limit is reached first.
            FsyncPolicy.Periodic periodic => _unflushedMessages >= periodic.Messages || now - _lastFlushMs >= periodic.IntervalMs,
            _ => false,
        };
        if (due)
            FlushLocked(nextOffset);
    }

    private void FlushLocked(long nextOffset)
    {
        _end.Active.Flush();
        _unflushedMessages = 0;
        _lastFlushMs = NowMs();
        Interlocked.Increment(ref _flushCount);
        Interlocked.Exchange(ref _flushedOffset, nextOffset);
    }

    private void FlushIfDue()
    {
        lock (_appendLock)
        {
            if (_disposed || _unflushedMessages == 0 || Config.FsyncPolicy is not FsyncPolicy.Periodic { IntervalMs: { } intervalMs })
                return;
            if (NowMs() - _lastFlushMs >= intervalMs)
                FlushLocked(_end.NextOffset);
        }
    }

    // ---- Read ----

    /// <summary>
    /// Reads records from <paramref name="offset"/> on: whole batches until <paramref name="maxBytes"/> (always at least one
    /// batch). The start is found through the segment's sparse offset index, then a short scan.
    /// </summary>
    public Result<LogReadResult, ReadError> Read(long offset, int maxBytes = 1024 * 1024)
    {
        ArgumentOutOfRangeException.ThrowIfNegativeOrZero(maxBytes);
        var spin = new SpinWait();
        while (true)
        {
            var end = _end; // acquire: everything below end.Position is fully written
            var segments = _segments;
            var start = segments[0].BaseOffset;
            if (offset < start || offset > end.NextOffset)
                return Result<LogReadResult, ReadError>.Failure(new ReadError(
                    ReadErrorCode.OffsetOutOfRange, $"Offset {offset} is outside the log ({start} to {end.NextOffset}).", start, end.NextOffset));

            var accumulator = new ReadAccumulator(maxBytes);
            if (offset < end.NextOffset && !TryReadSegments(segments, end, offset, accumulator))
            {
                ObjectDisposedException.ThrowIf(Volatile.Read(ref _disposed), this); // closed: its segments will never come back
                spin.SpinOnce(); // a segment was replaced by compaction or deleted while we read: look again
                continue;
            }

            var next = accumulator.Records.Count > 0 ? accumulator.NextOffset : end.NextOffset;
            return Result<LogReadResult, ReadError>.Success(new LogReadResult(accumulator.Records, next, end.NextOffset, accumulator.Diagnostics));
        }
    }

    private static bool TryReadSegments(LogSegment[] segments, LogEnd end, long offset, ReadAccumulator accumulator)
    {
        for (var i = FindSegment(segments, offset); i < segments.Length; i++)
        {
            var segment = segments[i];
            var isActive = ReferenceEquals(segment, end.Active);
            if (!isActive && segment.BaseOffset >= end.NextOffset)
                break; // a segment rolled after this read took its snapshot
            if (!segment.TryEnterRead())
                return false;
            try
            {
                if (segment.ReadInto(offset, isActive ? end.Position : segment.Size, accumulator))
                    break;
            }
            finally
            {
                segment.ExitRead();
            }

            if (isActive)
                break;
        }

        return true;
    }

    /// <summary>The first offset whose record timestamp is at or after <paramref name="timestamp"/>; null when there is none.</summary>
    public long? FindOffsetByTimestamp(long timestamp) => FindOffsetByTimestamp(timestamp, out _);

    /// <summary>As <see cref="FindOffsetByTimestamp(long)"/>, with the work it did (to prove it is an index lookup, not a scan).</summary>
    public long? FindOffsetByTimestamp(long timestamp, out TimeLookupDiagnostics diagnostics)
    {
        var spin = new SpinWait();
        while (true)
        {
            var end = _end;
            var segments = _segments;
            var retry = false;
            var work = new TimeLookupAccumulator();
            foreach (var segment in segments)
            {
                var isActive = ReferenceEquals(segment, end.Active);
                if (!isActive && segment.BaseOffset >= end.NextOffset)
                    break;
                if (segment.MaxTimestamp < timestamp)
                {
                    work.SegmentsSkipped++;
                    if (isActive)
                        break;
                    continue;
                }

                if (!segment.TryEnterRead())
                {
                    retry = true;
                    break;
                }

                try
                {
                    var found = segment.FindOffsetByTimestamp(timestamp, isActive ? end.Position : segment.Size, work);
                    if (found is not null)
                    {
                        diagnostics = work.Diagnostics;
                        return found;
                    }
                }
                finally
                {
                    segment.ExitRead();
                }

                if (isActive)
                    break;
            }

            if (!retry)
            {
                diagnostics = work.Diagnostics;
                return null;
            }

            spin.SpinOnce();
        }
    }

    private static int FindSegment(LogSegment[] segments, long offset)
    {
        var low = 0;
        var high = segments.Length - 1;
        var found = 0;
        while (low <= high)
        {
            var mid = (low + high) >>> 1;
            if (segments[mid].BaseOffset <= offset)
            {
                found = mid;
                low = mid + 1;
            }
            else
            {
                high = mid - 1;
            }
        }

        return found;
    }

    // ---- Close ----

    /// <summary>Clean shutdown: flush, seal the active segment's indexes, then write the clean-shutdown marker.</summary>
    public void Dispose()
    {
        _maintenance.Wait();
        try
        {
            lock (_appendLock)
            {
                if (_disposed)
                    return;
                _disposed = true;
                _flushTimer?.Dispose();

                var segments = _segments;
                foreach (var segment in segments.Take(segments.Length - 1))
                    segment.Retire();
                segments[^1].CloseCleanly();

                using (var marker = new FileStream(Path.Combine(Directory, LogFiles.CleanShutdownMarker), FileMode.Create, FileAccess.Write))
                    marker.Flush(flushToDisk: true);
                _lockFile.Dispose();
            }
        }
        finally
        {
            _maintenance.Release();
        }
    }

    /// <summary>
    /// For tests: lets go of every file the way a killed process would, without flushing, sealing or writing the
    /// clean-shutdown marker. What was written to the maps stays in the operating system's page cache.
    /// </summary>
    internal void Abandon()
    {
        lock (_appendLock)
        {
            if (_disposed)
                return;
            _disposed = true;
            _flushTimer?.Dispose();
            foreach (var segment in _segments)
                segment.Retire();
            _lockFile.Dispose();
        }
    }

    private long NowMs() => _time.GetUtcNow().ToUnixTimeMilliseconds();

    // ---- Interrupted operations ----

    /// <summary>
    /// Undoes compaction output that never became visible (.cleaned), finishes deletions (.deleted), and finishes swaps
    /// (.swap): a swap file holds a complete cleaned segment, so every original segment whose base offset falls inside its
    /// offset range is deleted and the swap files take their final names.
    /// </summary>
    private static void CompleteInterruptedOperations(string directory, RecoveryReport report)
    {
        foreach (var path in System.IO.Directory.EnumerateFiles(directory).ToList())
        {
            if (path.EndsWith(LogFiles.CleanedSuffix, StringComparison.Ordinal) || path.EndsWith(LogFiles.DeletedSuffix, StringComparison.Ordinal))
                File.Delete(path);
        }

        var swapExtension = LogFiles.LogExtension + LogFiles.SwapSuffix;
        foreach (var swapLog in System.IO.Directory.EnumerateFiles(directory, "*" + swapExtension).Order(StringComparer.Ordinal).ToList())
        {
            if (!LogFiles.TryParseBaseOffset(swapLog, swapExtension, out var baseOffset))
                continue;

            var length = (int)new FileInfo(swapLog).Length;
            long next = baseOffset;
            if (length > 0)
            {
                using var data = MappedFile.Open(swapLog, length, writable: false);
                next = LogSegment.Scan(data.Span, 0, baseOffset, strict: false, indexer: null).NextOffset;
            }

            foreach (var original in System.IO.Directory.EnumerateFiles(directory, "*" + LogFiles.LogExtension).ToList())
            {
                if (LogFiles.TryParseBaseOffset(original, LogFiles.LogExtension, out var b) && b >= baseOffset && b < Math.Max(next, baseOffset + 1))
                {
                    foreach (var path in LogFiles.SegmentPaths(directory, b))
                        LogFiles.DeleteIfExists(path);
                }
            }

            foreach (var path in LogFiles.SegmentPaths(directory, baseOffset))
                LogFiles.Rename(path + LogFiles.SwapSuffix, path);
            report.CompletedSwaps++;
        }

        foreach (var path in System.IO.Directory.EnumerateFiles(directory, "*" + LogFiles.SwapSuffix).ToList())
            File.Delete(path); // index swap files whose segment was already renamed: the index is rebuilt if needed
    }

    private long ReadCleanerCheckpoint()
    {
        var path = Path.Combine(Directory, LogFiles.CleanerCheckpoint);
        if (!File.Exists(path))
            return 0;
        var bytes = File.ReadAllBytes(path);
        if (bytes.Length != 12 || Crc32C.Compute(bytes.AsSpan(0, 8)) != BinaryPrimitives.ReadUInt32BigEndian(bytes.AsSpan(8)))
            return 0; // unreadable: the next compaction treats every closed segment as dirty, which is safe
        return BinaryPrimitives.ReadInt64BigEndian(bytes);
    }

    private void WriteCleanerCheckpoint(long offset)
    {
        var bytes = new byte[12];
        BinaryPrimitives.WriteInt64BigEndian(bytes, offset);
        BinaryPrimitives.WriteUInt32BigEndian(bytes.AsSpan(8), Crc32C.Compute(bytes.AsSpan(0, 8)));
        var path = Path.Combine(Directory, LogFiles.CleanerCheckpoint);
        var temp = path + ".tmp";
        using (var stream = new FileStream(temp, FileMode.Create, FileAccess.Write))
        {
            stream.Write(bytes);
            stream.Flush(flushToDisk: true);
        }

        File.Move(temp, path, overwrite: true);
    }
}
