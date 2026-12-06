namespace Crossdock.Messaging.Storage;

/// <summary>Receives the index entries of a segment as its batches are written or scanned.</summary>
internal interface IIndexSink
{
    void AddOffset(long offset, int position);

    void AddTime(long timestamp, long offset);
}

/// <summary>
/// The indexing rule, shared by appends, crash recovery, index rebuilds and compaction, so an index rebuilt from a segment
/// is the same as the one written with it:
/// a batch gets an offset index entry (its base offset → its position) when more than index-interval bytes of batches were
/// written since the previous entry; at the same moment, if the segment's largest timestamp has grown since the last time
/// index entry, a time index entry (largest timestamp → base offset of the batch that has it) is added. When the segment is
/// sealed, a final time index entry records its largest timestamp.
/// </summary>
internal sealed class SegmentIndexer(int indexIntervalBytes, IIndexSink sink)
{
    public long BytesSinceLastEntry { get; set; }

    public long MaxTimestamp { get; set; } = long.MinValue;

    public long OffsetOfMaxTimestamp { get; set; }

    public long LastTimeEntryTimestamp { get; set; } = long.MinValue;

    /// <summary>Makes the next batch get an offset index entry (used when a scan resumes at an index checkpoint).</summary>
    public void ForceNextEntry() => BytesSinceLastEntry = (long)indexIntervalBytes + 1;

    public void OnBatch(in BatchHeader header, int position)
    {
        if (header.MaxTimestamp > MaxTimestamp)
        {
            MaxTimestamp = header.MaxTimestamp;
            OffsetOfMaxTimestamp = header.BaseOffset;
        }

        if (BytesSinceLastEntry > indexIntervalBytes)
        {
            sink.AddOffset(header.BaseOffset, position);
            AddTimeEntryIfGrown();
            BytesSinceLastEntry = 0;
        }

        BytesSinceLastEntry += header.TotalSize;
    }

    /// <summary>Adds the final time index entry when the segment closes.</summary>
    public void Seal() => AddTimeEntryIfGrown();

    private void AddTimeEntryIfGrown()
    {
        if (MaxTimestamp <= LastTimeEntryTimestamp)
            return;
        sink.AddTime(MaxTimestamp, OffsetOfMaxTimestamp);
        LastTimeEntryTimestamp = MaxTimestamp;
    }
}

/// <summary>Collects index entries in memory, to write a sealed index file in one go.</summary>
internal sealed class MemoryIndexSink : IIndexSink
{
    private readonly long _baseOffset;
    private readonly List<byte> _offsets = [];
    private readonly List<byte> _times = [];

    public MemoryIndexSink(long baseOffset) => _baseOffset = baseOffset;

    public int OffsetCount { get; private set; }

    public int TimeCount { get; private set; }

    public void AddOffset(long offset, int position)
    {
        Span<byte> entry = stackalloc byte[IndexFile.OffsetEntrySize];
        IndexFile.EncodeOffsetEntry(entry, checked((int)(offset - _baseOffset)), position);
        _offsets.AddRange(entry);
        OffsetCount++;
    }

    public void AddTime(long timestamp, long offset)
    {
        Span<byte> entry = stackalloc byte[IndexFile.TimeEntrySize];
        IndexFile.EncodeTimeEntry(entry, timestamp, checked((int)(offset - _baseOffset)));
        _times.AddRange(entry);
        TimeCount++;
    }

    public void WriteSealed(string indexPath, string timeIndexPath, int segmentLength)
    {
        IndexFile.WriteSealed(indexPath, IndexKind.Offset, _baseOffset, _offsets.ToArray(), segmentLength);
        IndexFile.WriteSealed(timeIndexPath, IndexKind.Time, _baseOffset, _times.ToArray(), segmentLength);
    }
}

/// <summary>Writes index entries straight into the mapped index files of an active segment.</summary>
internal sealed class MappedIndexSink(IndexFile offsetIndex, IndexFile timeIndex) : IIndexSink
{
    public void AddOffset(long offset, int position) => offsetIndex.AppendOffset(offset, position);

    public void AddTime(long timestamp, long offset) => timeIndex.AppendTime(timestamp, offset);
}
