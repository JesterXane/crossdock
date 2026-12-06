using System.Globalization;
using System.IO.Hashing;

namespace Crossdock.Messaging.Topics;

/// <summary>
/// A contiguous, inclusive range [<see cref="Start"/>, <see cref="End"/>] of the unsigned 64-bit key hash space. Each
/// partition owns one; the active partitions of a topic tile the whole space with no gaps or overlaps.
/// </summary>
internal readonly record struct HashRange
{
    public HashRange(ulong start, ulong end)
    {
        if (start > end)
            throw new ArgumentException($"A hash range must start at or before its end ({start} > {end}).", nameof(start));
        Start = start;
        End = end;
    }

    public ulong Start { get; }

    public ulong End { get; }

    /// <summary>The whole hash space, 0 to 2^64 - 1.</summary>
    public static HashRange Full { get; } = new(0, ulong.MaxValue);

    /// <summary>The number of hash values in the range (up to 2^64, so wider than a ulong).</summary>
    public UInt128 Width => (UInt128)End - Start + 1;

    public bool Contains(ulong hash) => hash >= Start && hash <= End;

    public bool Contains(HashRange other) => Start <= other.Start && other.End <= End;

    public bool Overlaps(HashRange other) => Start <= other.End && other.Start <= End;

    /// <summary>True when <paramref name="right"/> starts right after this range ends.</summary>
    public bool IsFollowedBy(HashRange right) => End != ulong.MaxValue && End + 1 == right.Start;

    /// <summary>The range cut into <paramref name="count"/> contiguous ranges of equal width (the last ones one wider when it does not divide).</summary>
    public IReadOnlyList<HashRange> Divide(int count)
    {
        ArgumentOutOfRangeException.ThrowIfLessThan(count, 1);
        if ((UInt128)count > Width)
            throw new ArgumentOutOfRangeException(nameof(count), $"A range of width {Width} cannot be divided into {count} parts.");

        var ranges = new HashRange[count];
        for (var i = 0; i < count; i++)
        {
            var start = Start + (ulong)(Width * (UInt128)i / (UInt128)count);
            var end = i == count - 1 ? End : Start + (ulong)(Width * (UInt128)(i + 1) / (UInt128)count) - 1;
            ranges[i] = new HashRange(start, end);
        }

        return ranges;
    }

    /// <summary>The split points that divide the range into <paramref name="count"/> equal parts: the start of every part but the first.</summary>
    public IReadOnlyList<ulong> EqualSplitPoints(int count) => Divide(count).Skip(1).Select(r => r.Start).ToList();

    /// <summary>
    /// True when <paramref name="points"/> can split the range: one to <paramref name="maxPoints"/> points, strictly
    /// increasing, each above <see cref="Start"/> and at most <see cref="End"/>.
    /// </summary>
    public bool CanSplitAt(IReadOnlyList<ulong> points, int maxPoints)
    {
        if (points.Count < 1 || points.Count > maxPoints)
            return false;
        var previous = Start;
        foreach (var point in points)
        {
            if (point <= previous || point > End)
                return false;
            previous = point;
        }

        return true;
    }

    /// <summary>The children of a split at <paramref name="points"/>: [Start, p0 - 1], [p0, p1 - 1], ..., [pk, End].</summary>
    public IReadOnlyList<HashRange> SplitAt(IReadOnlyList<ulong> points)
    {
        if (!CanSplitAt(points, int.MaxValue))
            throw new ArgumentException($"The split points must be strictly increasing and inside ({Start}, {End}].", nameof(points));
        var children = new List<HashRange>(points.Count + 1);
        var start = Start;
        foreach (var point in points)
        {
            children.Add(new HashRange(start, point - 1));
            start = point;
        }

        children.Add(new HashRange(start, End));
        return children;
    }

    /// <summary>The union of two adjacent ranges.</summary>
    public HashRange Merge(HashRange right) =>
        IsFollowedBy(right) ? new HashRange(Start, right.End) : throw new ArgumentException($"{right} does not follow {this}.", nameof(right));

    /// <summary>True when the ranges, in any order, cover the whole hash space exactly: no gap, no overlap.</summary>
    public static bool TileTheSpace(IEnumerable<HashRange> ranges)
    {
        var sorted = ranges.OrderBy(r => r.Start).ToList();
        if (sorted.Count == 0 || sorted[0].Start != 0 || sorted[^1].End != ulong.MaxValue)
            return false;
        for (var i = 1; i < sorted.Count; i++)
        {
            if (!sorted[i - 1].IsFollowedBy(sorted[i]))
                return false;
        }

        return true;
    }

    public override string ToString() =>
        string.Create(CultureInfo.InvariantCulture, $"[{Start:X16}, {End:X16}]");
}

/// <summary>The partitioning hash of a record key: xxHash64 with seed 0.</summary>
internal static class KeyHash
{
    public static ulong Of(ReadOnlySpan<byte> key) => XxHash64.HashToUInt64(key);
}

/// <summary>
/// SQLite has no unsigned 64-bit integer. A hash bound is stored as a signed long with its sign bit flipped, which keeps the
/// order: 0 becomes long.MinValue and 2^64 - 1 becomes long.MaxValue, so stored values compare like the hashes.
/// </summary>
internal static class OrderedHash
{
    private const ulong SignBit = 0x8000_0000_0000_0000UL;

    public static long ToStored(ulong hash) => unchecked((long)(hash ^ SignBit));

    public static ulong FromStored(long stored) => unchecked((ulong)stored ^ SignBit);
}
