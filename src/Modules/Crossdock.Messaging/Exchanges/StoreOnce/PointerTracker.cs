using Crossdock.Messaging.Storage;

namespace Crossdock.Messaging.Exchanges.StoreOnce;

/// <summary>
/// What one queue partition's retained pointers hold on to: for each of its segments, the lowest offset it points at in
/// each exchange log partition. The retention hold of an exchange log partition is the lowest of these over every queue.
/// </summary>
/// <remarks>
/// <para>
/// Deliveries from one exchange log partition are serialized, so a queue partition holds that partition's pointers in
/// offset order. The lowest offset a queue partition still points at in exchange partition X is therefore the first pointer
/// to X in its oldest retained segment that has one; it rises only when retention deletes that segment.
/// </para>
/// <para>
/// Each pointer is scanned once: <see cref="Update"/> reads from where the last call stopped to the log end, and forgets
/// the segments retention deleted (a queue cannot compact, so a closed segment never changes). The first update after
/// startup reads the whole retained log.
/// </para>
/// </remarks>
internal sealed class PointerTracker
{
    private readonly List<SegmentPointers> _segments = [];
    private long _scanned = -1;

    /// <summary>Records scanned so far (for tests and diagnostics).</summary>
    public long RecordsScanned { get; private set; }

    /// <summary>Scans the pointers appended since the last update and forgets deleted segments.</summary>
    public void Update(PartitionLog log)
    {
        var start = log.LogStartOffset;
        _segments.RemoveAll(s => s.BaseOffset < start);
        var offset = Math.Max(_scanned, start);
        while (true)
        {
            var end = log.LogEndOffset;
            if (offset >= end)
                break;
            var read = log.Read(offset);
            if (read.IsFailure)
            {
                if (read.Error.LogStartOffset > offset)
                {
                    offset = read.Error.LogStartOffset;
                    continue;
                }

                break;
            }

            var bases = log.Segments.Select(s => s.BaseOffset).ToArray();
            foreach (var record in read.Value.Records)
            {
                RecordsScanned++;
                if (!record.IsPointer || record.Value is null)
                    continue;
                var position = PointerRecord.Decode(record.Value);
                SegmentFor(BaseOf(bases, record.Offset)).Note(position);
            }

            if (read.Value.NextOffset <= offset)
                break;
            offset = read.Value.NextOffset;
        }

        _scanned = offset;
    }

    /// <summary>The lowest offset the retained pointers reference in each exchange partition, as of the last update.</summary>
    public void CollectLowest(IDictionary<Guid, long> lowest)
    {
        foreach (var segment in _segments)
        {
            foreach (var (partition, offset) in segment.First)
            {
                if (!lowest.TryGetValue(partition, out var current) || offset < current)
                    lowest[partition] = offset;
            }
        }
    }

    private SegmentPointers SegmentFor(long baseOffset)
    {
        if (_segments.Count > 0 && _segments[^1].BaseOffset == baseOffset)
            return _segments[^1];
        var segment = new SegmentPointers(baseOffset);
        _segments.Add(segment);
        return segment;
    }

    private static long BaseOf(long[] bases, long offset)
    {
        var index = Array.BinarySearch(bases, offset);
        return bases[index >= 0 ? index : Math.Max(0, ~index - 1)];
    }

    private sealed class SegmentPointers(long baseOffset)
    {
        public long BaseOffset => baseOffset;

        public Dictionary<Guid, long> First { get; } = [];

        public void Note(ExchangePosition position)
        {
            if (!First.TryGetValue(position.PartitionId, out var first) || position.Offset < first)
                First[position.PartitionId] = position.Offset;
        }
    }
}
