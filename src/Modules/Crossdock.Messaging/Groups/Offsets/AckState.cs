namespace Crossdock.Messaging.Groups.Offsets;

/// <summary>
/// A group's acks in one partition: the committed offset (every offset below it is acked) and the acked ranges above it.
/// The committed offset advances to the lowest unacked offset as soon as the acks below it are complete. Not thread-safe:
/// the group runtime holds its lock.
/// </summary>
internal sealed class AckState
{
    private readonly List<OffsetRange> _ranges = [];

    public AckState(long committed) => Committed = committed;

    public AckState(OffsetSnapshot snapshot)
    {
        Committed = snapshot.Committed;
        _ranges.AddRange(snapshot.Acked);
    }

    public long Committed { get; private set; }

    public IReadOnlyList<OffsetRange> Ranges => _ranges;

    public long AckedAbove
    {
        get
        {
            long sum = 0;
            foreach (var range in _ranges)
                sum += range.Length;
            return sum;
        }
    }

    public bool IsAcked(long offset)
    {
        if (offset < Committed)
            return true;
        var index = Find(offset);
        return index >= 0 && _ranges[index].Start <= offset && offset < _ranges[index].End;
    }

    public void Ack(long offset) => Ack(offset, offset + 1);

    /// <summary>Marks [start, end) acked and advances the committed offset over any acks now contiguous with it.</summary>
    public void Ack(long start, long end)
    {
        start = Math.Max(start, Committed);
        if (end <= start)
            return;

        // Merge with every range that overlaps or touches [start, end).
        var before = Find(start);
        var first = before >= 0 && _ranges[before].End >= start ? before : before + 1;
        if (first == _ranges.Count)
        {
            _ranges.Add(new OffsetRange(start, end));
        }
        else
        {
            var last = first;
            while (last < _ranges.Count && _ranges[last].Start <= end)
                last++;
            if (last > first)
            {
                start = Math.Min(start, _ranges[first].Start);
                end = Math.Max(end, _ranges[last - 1].End);
                _ranges.RemoveRange(first, last - first);
            }

            _ranges.Insert(first, new OffsetRange(start, end));
        }

        if (_ranges.Count > 0 && _ranges[0].Start <= Committed)
        {
            Committed = Math.Max(Committed, _ranges[0].End);
            _ranges.RemoveAt(0);
        }
    }

    /// <summary>Moves the committed offset up to <paramref name="offset"/> (retention deleted the records below it).</summary>
    public void AdvanceTo(long offset)
    {
        if (offset <= Committed)
            return;
        Committed = offset;
        while (_ranges.Count > 0 && _ranges[0].End <= Committed)
            _ranges.RemoveAt(0);
        if (_ranges.Count > 0 && _ranges[0].Start <= Committed)
        {
            Committed = _ranges[0].End;
            _ranges.RemoveAt(0);
        }
    }

    public OffsetSnapshot Snapshot(long nowMs) => new(Committed, nowMs, [.. _ranges]);

    /// <summary>The index of the last range starting at or before <paramref name="offset"/>; -1 when none does.</summary>
    private int Find(long offset)
    {
        int lo = 0, hi = _ranges.Count - 1, found = -1;
        while (lo <= hi)
        {
            var mid = (lo + hi) / 2;
            if (_ranges[mid].Start <= offset)
            {
                found = mid;
                lo = mid + 1;
            }
            else
            {
                hi = mid - 1;
            }
        }

        return found;
    }
}
