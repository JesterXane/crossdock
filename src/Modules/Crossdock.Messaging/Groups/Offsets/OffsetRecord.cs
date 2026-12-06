using System.Buffers.Binary;
using Crossdock.Messaging.Storage;

namespace Crossdock.Messaging.Groups.Offsets;

/// <summary>Whose progress an offsets record holds: one group in one partition.</summary>
internal readonly record struct OffsetKey(Guid GroupId, Guid PartitionId);

/// <summary>An acked range of offsets, [<see cref="Start"/>, <see cref="End"/>).</summary>
internal readonly record struct OffsetRange(long Start, long End)
{
    public long Length => End - Start;
}

/// <summary>
/// A group's progress in one partition: every offset below <see cref="Committed"/> is acked, and so is every offset in
/// <see cref="Acked"/> (sorted, disjoint, not adjacent, all above the committed offset).
/// </summary>
internal sealed record OffsetSnapshot(long Committed, long CommittedAtMs, IReadOnlyList<OffsetRange> Acked)
{
    /// <summary>The number of acked messages above the committed offset.</summary>
    public long AckedAbove => Acked.Sum(r => r.Length);
}

/// <summary>
/// A record of the internal compacted topic <c>__consumer_offsets</c>: a snapshot of one group's progress in one partition.
/// The latest record of a key wins; compaction keeps only that one. Big-endian; Guids in RFC 4122 byte order (like the
/// MSG 3 pointer records).
/// <code>
/// key (34 bytes)
/// offset size field
///      0    1 key version       1
///      1    1 record type       1 = partition state
///      2   16 group id          messaging_consumer_groups.Id
///     18   16 partition id      messaging_partitions.Id
///
/// value (21 + 16 n bytes)
///      0    1 value version     1
///      1    8 committed offset  int64: every offset below it is acked
///      9    8 commit time       int64, Unix ms
///     17    4 range count n     int32
///     21 16 n acked ranges      n × (start int64, end int64), [start, end), sorted, disjoint, above the committed offset
/// </code>
/// A tombstone (null value) removes the key: written when the group is deleted, or when a retired partition is fully
/// committed. Encoded and decoded by this code only.
/// </summary>
internal static class OffsetRecord
{
    public const byte KeyVersion = 1;
    public const byte PartitionStateType = 1;
    public const byte ValueVersion = 1;
    public const int KeySize = 34;
    public const int ValueHeaderSize = 21;
    public const int RangeSize = 16;

    public static byte[] EncodeKey(OffsetKey key)
    {
        var bytes = new byte[KeySize];
        bytes[0] = KeyVersion;
        bytes[1] = PartitionStateType;
        key.GroupId.TryWriteBytes(bytes.AsSpan(2, 16), bigEndian: true, out _);
        key.PartitionId.TryWriteBytes(bytes.AsSpan(18, 16), bigEndian: true, out _);
        return bytes;
    }

    public static OffsetKey DecodeKey(ReadOnlySpan<byte> key)
    {
        if (key.Length != KeySize || key[0] != KeyVersion || key[1] != PartitionStateType)
            throw new LogCorruptionException($"An offsets key is {KeySize} bytes starting with version {KeyVersion} and type {PartitionStateType}; this one is {key.Length} bytes.");
        return new OffsetKey(new Guid(key.Slice(2, 16), bigEndian: true), new Guid(key.Slice(18, 16), bigEndian: true));
    }

    public static byte[] EncodeValue(OffsetSnapshot snapshot)
    {
        var bytes = new byte[ValueHeaderSize + (RangeSize * snapshot.Acked.Count)];
        bytes[0] = ValueVersion;
        BinaryPrimitives.WriteInt64BigEndian(bytes.AsSpan(1), snapshot.Committed);
        BinaryPrimitives.WriteInt64BigEndian(bytes.AsSpan(9), snapshot.CommittedAtMs);
        BinaryPrimitives.WriteInt32BigEndian(bytes.AsSpan(17), snapshot.Acked.Count);
        for (var i = 0; i < snapshot.Acked.Count; i++)
        {
            var at = ValueHeaderSize + (RangeSize * i);
            BinaryPrimitives.WriteInt64BigEndian(bytes.AsSpan(at), snapshot.Acked[i].Start);
            BinaryPrimitives.WriteInt64BigEndian(bytes.AsSpan(at + 8), snapshot.Acked[i].End);
        }

        return bytes;
    }

    public static OffsetSnapshot DecodeValue(ReadOnlySpan<byte> value)
    {
        if (value.Length < ValueHeaderSize || value[0] != ValueVersion)
            throw new LogCorruptionException($"An offsets value starts with version {ValueVersion} and is at least {ValueHeaderSize} bytes; this one is {value.Length} bytes.");
        var committed = BinaryPrimitives.ReadInt64BigEndian(value[1..]);
        var at = BinaryPrimitives.ReadInt64BigEndian(value[9..]);
        var count = BinaryPrimitives.ReadInt32BigEndian(value[17..]);
        if (count < 0 || value.Length != ValueHeaderSize + ((long)RangeSize * count))
            throw new LogCorruptionException($"An offsets value of {count} ranges has the wrong length ({value.Length} bytes).");
        if (committed < 0)
            throw new LogCorruptionException($"An offsets value has a negative committed offset ({committed}).");

        var ranges = new OffsetRange[count];
        var previousEnd = committed;
        for (var i = 0; i < count; i++)
        {
            var start = BinaryPrimitives.ReadInt64BigEndian(value[(ValueHeaderSize + (RangeSize * i))..]);
            var end = BinaryPrimitives.ReadInt64BigEndian(value[(ValueHeaderSize + (RangeSize * i) + 8)..]);
            if (start <= previousEnd || end <= start)
                throw new LogCorruptionException($"Acked range {i} [{start}, {end}) of an offsets value is not sorted, disjoint and above the committed offset {committed}.");
            ranges[i] = new OffsetRange(start, end);
            previousEnd = end;
        }

        return new OffsetSnapshot(committed, at, ranges);
    }
}
