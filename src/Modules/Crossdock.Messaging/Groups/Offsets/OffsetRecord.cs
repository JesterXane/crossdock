using System.Buffers.Binary;
using System.Text;
using Crossdock.Messaging.Storage;

namespace Crossdock.Messaging.Groups.Offsets;

/// <summary>
/// Whose progress an offsets record holds: one group in one partition. <see cref="Type"/> is
/// <see cref="OffsetRecord.PartitionStateType"/> for a source partition, or <see cref="OffsetRecord.RedriveStateType"/> for
/// the partition of one of the group's dead-letter queues. MSG 6 adds two marker types that hold no progress:
/// <see cref="OffsetRecord.RewindPendingType"/> (the partition id field is the rewound topic's id) and
/// <see cref="OffsetRecord.PromotionType"/> (the group is the promoted shadow, the partition id field the retired live group).
/// MSG 8 adds <see cref="OffsetRecord.InboxReadType"/>, which belongs to no group: the group id field holds a reply inbox's id
/// and the partition id field the inbox topic's one partition.
/// </summary>
internal readonly record struct OffsetKey(Guid GroupId, Guid PartitionId, byte Type = OffsetRecord.PartitionStateType);

/// <summary>An acked range of offsets, [<see cref="Start"/>, <see cref="End"/>).</summary>
internal readonly record struct OffsetRange(long Start, long End)
{
    public long Length => End - Start;
}

/// <summary>A message that has failed attempts and is not acked yet: it is retried with this count after a restart.</summary>
internal readonly record struct RetryEntry(long Offset, int FailedAttempts);

/// <summary>Why a message was given up on, as stored: the reason, the attempts, when, and a nack's reason text.</summary>
internal sealed record StoredCause(FailureKind Kind, int Attempts, long AtMs, string? Detail);

/// <summary>Where a parked entry is: waiting for its dead-letter append, or dead-lettered.</summary>
internal enum ParkState : byte
{
    /// <summary>Given up on; the append to the dead-letter queue is not confirmed yet. The position is the DLQ's log end when it was decided.</summary>
    Pending = 1,

    /// <summary>In the dead-letter queue at the position, and acked in the source partition.</summary>
    DeadLettered = 2,
}

/// <summary>
/// A parked entry of a source partition. <see cref="Origin"/> is null for an own park (this partition holds the message given
/// up on: <see cref="ParkedOffset"/>, <see cref="DeadLetterId"/>, ...), or the partition the hold came from when the park was
/// carried over a split or merge: then the key's messages here wait until it is done in the origin partition. A null key is a
/// keyless record given up on (pending only: a keyless record holds nothing, so it is never parked once dead-lettered).
/// </summary>
internal sealed record ParkEntry(
    byte[]? Key, Guid? Origin, long ParkedOffset, ParkState State, Guid DeadLetterId, long DlqPosition, StoredCause? Cause)
{
    public static ParkEntry Inherited(byte[] key, Guid origin) => new(key, origin, -1, ParkState.DeadLettered, Guid.Empty, -1, null);

    public bool IsOwn => Origin is null;
}

/// <summary>DLQ offsets [Start, End) a redrive (its audit action) asked to deliver again.</summary>
internal readonly record struct EligibleRange(long Start, long End, Guid RedriveActionId);

/// <summary>
/// A redriven dead letter (at <see cref="OldOffset"/>) that failed its attempts again: it goes back to the DLQ as a new letter
/// <see cref="NewId"/>. <see cref="DlqLogEnd"/> is the DLQ's log end when that was decided, where the new letter is searched
/// for after a crash.
/// </summary>
internal sealed record ReletterEntry(long OldOffset, Guid NewId, long DlqLogEnd, StoredCause Cause, Guid RedriveActionId);

/// <summary>
/// A group's progress in one partition: every offset below <see cref="Committed"/> is acked, and so is every offset in
/// <see cref="Acked"/> (sorted, disjoint, not adjacent, all above the committed offset). For a source partition (type 1)
/// also the failed attempts of unacked messages and the parked keys; for a dead-letter queue partition (type 2), "acked"
/// means resolved (redriven, discarded or sent back to the DLQ), plus the redrive requests and the letters going back.
/// </summary>
internal sealed record OffsetSnapshot(long Committed, long CommittedAtMs, IReadOnlyList<OffsetRange> Acked)
{
    public IReadOnlyList<RetryEntry> Retries { get; init; } = [];

    public IReadOnlyList<ParkEntry> Parks { get; init; } = [];

    public IReadOnlyList<EligibleRange> Eligible { get; init; } = [];

    public IReadOnlyList<ReletterEntry> Reletters { get; init; } = [];

    /// <summary>The number of acked messages above the committed offset.</summary>
    public long AckedAbove => Acked.Sum(r => r.Length);

    public bool HasPendingDeadLetters => Parks.Any(p => p.IsOwn && p.State == ParkState.Pending) || Reletters.Count > 0;
}

/// <summary>
/// A record of the internal compacted topic <c>__consumer_offsets</c>. The latest record of a key wins; compaction keeps only
/// that one. Big-endian; Guids in RFC 4122 byte order (like the MSG 3 pointer records).
/// <code>
/// key (34 bytes)
/// offset size field
///      0    1 key version       1
///      1    1 record type       1 = partition state, 2 = dead-letter queue (redrive) state,
///                               3 = rewind pending (MSG 6), 4 = promotion (MSG 6), 5 = inbox read position (MSG 8)
///      2   16 group id          messaging_consumer_groups.Id (type 4: the promoted shadow group; type 5: messaging_reply_inboxes.Id)
///     18   16 partition id      type 1: messaging_partitions.Id of a source partition; type 2: of the DLQ topic's partition;
///                               type 3: the rewound topic's messaging_topics.Id; type 4: the retired live group's id;
///                               type 5: the inbox topic's one partition
///
/// type 1 value, version 1 (MSG 4; still read, never written)
///      0    1 value version     1
///      1    8 committed offset  int64: every offset below it is acked
///      9    8 commit time       int64, Unix ms
///     17    4 range count n     int32
///     21 16 n acked ranges      n × (start int64, end int64), [start, end), sorted, disjoint, above the committed offset
///
/// type 1 value, version 2 (MSG 5): version 1's fields after the version byte 2, then
///          4 retry count r      int32
///       12 r retries            r × (offset int64, failed attempts int32), sorted, unacked, at or above the committed offset
///          4 park count p       int32
///            p parks, each:
///          1 kind               1 = own, 2 = inherited (carried over a split or merge)
///          4 key length k       int32; -1 = no key (an own, pending keyless record)
///          k key
///   own:   8 parked offset      int64: the message given up on
///          1 state              1 = pending (DLQ append not confirmed), 2 = dead-lettered
///         16 dead-letter id     the __dlq.id header of its letter
///          8 DLQ position       int64: pending = the DLQ's log end when decided; dead-lettered = the letter's DLQ offset
///        cause (below)
///   inherited:
///         16 origin partition   the partition the hold came from: the key's messages here wait until it is done there
///
/// type 2 value, version 1 (MSG 5)
///      0    1 value version     1
///      1    8 resolved offset   int64: every DLQ offset below it is resolved
///      9    8 time              int64, Unix ms
///     17    4 range count n     int32
///     21 16 n resolved ranges   as type 1's acked ranges
///          4 eligible count e   int32
///       32 e eligible ranges    e × (start int64, end int64, redrive action id 16), sorted, disjoint, unresolved
///          4 retry count r      int32
///       12 r retries            as type 1
///          4 reletter count q   int32
///            q reletters, each:
///          8 old DLQ offset     int64: the redriven letter that failed again
///         16 new dead-letter id
///          8 DLQ log end        int64, when it was decided
///         16 redrive action id
///        cause (below)
///
/// cause
///          1 reason             1 = nack, 2 = visibility timeout
///          4 attempts           int32
///          8 given up at        int64, Unix ms
///          4 detail length d    int32; -1 = none
///          d detail             UTF-8: a nack's reason
/// </code>
/// Types 3 and 4 (MSG 6) are markers, encoded by <see cref="Replay.ReplayMarkers"/>: a type 3 record is written in the
/// same record batch as a rewind's new snapshots and says "this rewind happened; its audit may not be written yet"; a type 4
/// record is written in the same batch as a promotion's switch and says "this promotion happened; its database step may not
/// be done yet". Each is tombstoned once its follow-up is done; at startup any that is left is finished first.
///
/// Type 5 (MSG 8) is a reply inbox's read position: the key's group id field holds the inbox id and its partition id field
/// the inbox topic's one partition; the value is type 1's version 2 layout (version byte 2), whose committed offset is the
/// inbox offset below which every reply has been read (handed to its caller or recorded as late). Its range, retry and park
/// counts are 0. It is written after every read of the inbox, before the read's caller goes on, and tombstoned when the inbox
/// is deleted. Group code ignores it (<see cref="IsGroupType"/>).
///
/// A tombstone (null value) removes the key: written when the group is deleted, when a retired partition is fully
/// committed, when a marker's follow-up is done, or when a reply inbox is deleted. Encoded and decoded by this code only.
/// </summary>
internal static class OffsetRecord
{
    public const byte KeyVersion = 1;
    public const byte PartitionStateType = 1;
    public const byte RedriveStateType = 2;
    public const byte RewindPendingType = 3;
    public const byte PromotionType = 4;
    public const byte InboxReadType = 5;
    public const byte ValueVersion1 = 1;
    public const byte ValueVersion2 = 2;
    public const byte RedriveValueVersion = 1;
    public const int KeySize = 34;
    public const int ValueHeaderSize = 21;
    public const int RangeSize = 16;

    private const byte OwnKind = 1;
    private const byte InheritedKind = 2;

    public static byte[] EncodeKey(OffsetKey key)
    {
        var bytes = new byte[KeySize];
        bytes[0] = KeyVersion;
        bytes[1] = key.Type;
        key.GroupId.TryWriteBytes(bytes.AsSpan(2, 16), bigEndian: true, out _);
        key.PartitionId.TryWriteBytes(bytes.AsSpan(18, 16), bigEndian: true, out _);
        return bytes;
    }

    public static OffsetKey DecodeKey(ReadOnlySpan<byte> key)
    {
        if (key.Length != KeySize || key[0] != KeyVersion || key[1] is not (PartitionStateType or RedriveStateType or RewindPendingType or PromotionType or InboxReadType))
            throw new LogCorruptionException($"An offsets key is {KeySize} bytes starting with version {KeyVersion} and type {PartitionStateType} to {InboxReadType}; this one is {key.Length} bytes.");
        return new OffsetKey(new Guid(key.Slice(2, 16), bigEndian: true), new Guid(key.Slice(18, 16), bigEndian: true), key[1]);
    }

    /// <summary>True for the types whose value has type 1's layout: type 1 itself, and type 5 (an inbox's read position).</summary>
    public static bool HasPartitionLayout(byte type) => type is PartitionStateType or InboxReadType;

    /// <summary>True for the types that belong to a consumer group (1 to 4); type 5 belongs to a reply inbox.</summary>
    public static bool IsGroupType(byte type) => type is not InboxReadType;

    /// <summary>Encodes a value: types 1 and 5 as version 2, type 2 as version 1.</summary>
    public static byte[] EncodeValue(OffsetSnapshot snapshot, byte type = PartitionStateType)
    {
        var writer = new Writer();
        writer.Byte(HasPartitionLayout(type) ? ValueVersion2 : RedriveValueVersion);
        writer.Int64(snapshot.Committed);
        writer.Int64(snapshot.CommittedAtMs);
        writer.Int32(snapshot.Acked.Count);
        foreach (var range in snapshot.Acked)
        {
            writer.Int64(range.Start);
            writer.Int64(range.End);
        }

        if (type == RedriveStateType)
        {
            writer.Int32(snapshot.Eligible.Count);
            foreach (var range in snapshot.Eligible)
            {
                writer.Int64(range.Start);
                writer.Int64(range.End);
                writer.Guid(range.RedriveActionId);
            }
        }

        writer.Int32(snapshot.Retries.Count);
        foreach (var retry in snapshot.Retries)
        {
            writer.Int64(retry.Offset);
            writer.Int32(retry.FailedAttempts);
        }

        if (HasPartitionLayout(type))
        {
            writer.Int32(snapshot.Parks.Count);
            foreach (var park in snapshot.Parks)
            {
                writer.Byte(park.IsOwn ? OwnKind : InheritedKind);
                writer.Bytes(park.Key);
                if (park.Origin is { } origin)
                {
                    writer.Guid(origin);
                    continue;
                }

                writer.Int64(park.ParkedOffset);
                writer.Byte((byte)park.State);
                writer.Guid(park.DeadLetterId);
                writer.Int64(park.DlqPosition);
                writer.Cause(park.Cause ?? throw new InvalidOperationException("An own park has a cause."));
            }
        }
        else
        {
            writer.Int32(snapshot.Reletters.Count);
            foreach (var reletter in snapshot.Reletters)
            {
                writer.Int64(reletter.OldOffset);
                writer.Guid(reletter.NewId);
                writer.Int64(reletter.DlqLogEnd);
                writer.Guid(reletter.RedriveActionId);
                writer.Cause(reletter.Cause);
            }
        }

        return writer.ToArray();
    }

    /// <summary>True for the marker types (3 and 4), whose values are not snapshots.</summary>
    public static bool IsMarker(byte type) => type is RewindPendingType or PromotionType;

    /// <summary>Decodes a type 1 value (version 1 or 2).</summary>
    public static OffsetSnapshot DecodeValue(ReadOnlySpan<byte> value) => DecodeValue(value, PartitionStateType);

    public static OffsetSnapshot DecodeValue(ReadOnlySpan<byte> value, byte type)
    {
        if (value.Length < ValueHeaderSize)
            throw new LogCorruptionException($"An offsets value is at least {ValueHeaderSize} bytes; this one is {value.Length} bytes.");
        var version = value[0];
        if (type == PartitionStateType && version is not (ValueVersion1 or ValueVersion2))
            throw new LogCorruptionException($"An offsets value of type 1 has version {ValueVersion1} or {ValueVersion2}, not {version}.");
        if (type == RedriveStateType && version != RedriveValueVersion)
            throw new LogCorruptionException($"An offsets value of type 2 has version {RedriveValueVersion}, not {version}.");
        if (type == InboxReadType && version != ValueVersion2)
            throw new LogCorruptionException($"An offsets value of type 5 has version {ValueVersion2}, not {version}.");

        var reader = new Reader(value, 1);
        var committed = reader.Int64();
        var at = reader.Int64();
        var count = reader.Int32();
        if (committed < 0)
            throw new LogCorruptionException($"An offsets value has a negative committed offset ({committed}).");
        if (count < 0 || (type == PartitionStateType && version == ValueVersion1 && value.Length != ValueHeaderSize + ((long)RangeSize * count)))
            throw new LogCorruptionException($"An offsets value of {count} ranges has the wrong length ({value.Length} bytes).");
        reader.Need((long)RangeSize * count);

        var ranges = new OffsetRange[count];
        var previousEnd = committed;
        for (var i = 0; i < count; i++)
        {
            var start = reader.Int64();
            var end = reader.Int64();
            if (start <= previousEnd || end <= start)
                throw new LogCorruptionException($"Acked range {i} [{start}, {end}) of an offsets value is not sorted, disjoint and above the committed offset {committed}.");
            ranges[i] = new OffsetRange(start, end);
            previousEnd = end;
        }

        var snapshot = new OffsetSnapshot(committed, at, ranges);
        if (type == PartitionStateType && version == ValueVersion1)
            return snapshot; // MSG 4: no retries, no parks

        var eligible = new List<EligibleRange>();
        if (type == RedriveStateType)
        {
            var e = reader.Count(32);
            for (var i = 0; i < e; i++)
                eligible.Add(new EligibleRange(reader.Int64(), reader.Int64(), reader.Guid()));
        }

        var retries = new List<RetryEntry>();
        var r = reader.Count(12);
        for (var i = 0; i < r; i++)
            retries.Add(new RetryEntry(reader.Int64(), reader.Int32()));

        var parks = new List<ParkEntry>();
        var reletters = new List<ReletterEntry>();
        if (HasPartitionLayout(type))
        {
            var p = reader.Count(5);
            for (var i = 0; i < p; i++)
            {
                var kind = reader.Byte();
                var key = reader.Bytes();
                if (kind == InheritedKind)
                {
                    parks.Add(ParkEntry.Inherited(key ?? throw new LogCorruptionException("An inherited park has a key."), reader.Guid()));
                    continue;
                }

                if (kind != OwnKind)
                    throw new LogCorruptionException($"A park entry has kind {kind}.");
                var offset = reader.Int64();
                var state = (ParkState)reader.Byte();
                if (state is not (ParkState.Pending or ParkState.DeadLettered))
                    throw new LogCorruptionException($"A park entry has state {(byte)state}.");
                parks.Add(new ParkEntry(key, null, offset, state, reader.Guid(), reader.Int64(), reader.Cause()));
            }
        }
        else
        {
            var q = reader.Count(8 + 16 + 8 + 16 + 21);
            for (var i = 0; i < q; i++)
            {
                var oldOffset = reader.Int64();
                var newId = reader.Guid();
                var logEnd = reader.Int64();
                var actionId = reader.Guid();
                reletters.Add(new ReletterEntry(oldOffset, newId, logEnd, reader.Cause(), actionId));
            }
        }

        if (!reader.AtEnd)
            throw new LogCorruptionException($"An offsets value has {value.Length - reader.Position} bytes after its last field.");
        return snapshot with { Retries = retries, Parks = parks, Eligible = eligible, Reletters = reletters };
    }

    private sealed class Writer
    {
        private readonly MemoryStream _stream = new();
        private readonly byte[] _buffer = new byte[16];

        public void Byte(byte value) => _stream.WriteByte(value);

        public void Int32(int value)
        {
            BinaryPrimitives.WriteInt32BigEndian(_buffer, value);
            _stream.Write(_buffer, 0, 4);
        }

        public void Int64(long value)
        {
            BinaryPrimitives.WriteInt64BigEndian(_buffer, value);
            _stream.Write(_buffer, 0, 8);
        }

        public void Guid(Guid value)
        {
            value.TryWriteBytes(_buffer, bigEndian: true, out _);
            _stream.Write(_buffer, 0, 16);
        }

        public void Bytes(byte[]? value)
        {
            Int32(value?.Length ?? -1);
            if (value is not null)
                _stream.Write(value);
        }

        public void Cause(StoredCause cause)
        {
            Byte(cause.Kind switch
            {
                FailureKind.Nack => 1,
                FailureKind.VisibilityTimeout => 2,
                FailureKind.Expired => 3, // MSG 7: the value format stays version 2; older files never hold 3
                _ => throw new ArgumentOutOfRangeException(nameof(cause), cause.Kind, null),
            });
            Int32(cause.Attempts);
            Int64(cause.AtMs);
            Bytes(cause.Detail is null ? null : Encoding.UTF8.GetBytes(cause.Detail));
        }

        public byte[] ToArray() => _stream.ToArray();
    }

    private ref struct Reader(ReadOnlySpan<byte> value, int position)
    {
        private readonly ReadOnlySpan<byte> _value = value;

        public int Position { get; private set; } = position;

        public readonly bool AtEnd => Position == _value.Length;

        public readonly void Need(long bytes)
        {
            if (bytes < 0 || Position + bytes > _value.Length)
                throw new LogCorruptionException($"An offsets value ends early: {bytes} more bytes are needed at byte {Position} of {_value.Length}.");
        }

        public byte Byte()
        {
            Need(1);
            return _value[Position++];
        }

        public int Int32()
        {
            Need(4);
            var v = BinaryPrimitives.ReadInt32BigEndian(_value[Position..]);
            Position += 4;
            return v;
        }

        public long Int64()
        {
            Need(8);
            var v = BinaryPrimitives.ReadInt64BigEndian(_value[Position..]);
            Position += 8;
            return v;
        }

        public Guid Guid()
        {
            Need(16);
            var v = new Guid(_value.Slice(Position, 16), bigEndian: true);
            Position += 16;
            return v;
        }

        /// <summary>A count, checked against the bytes left (each item is at least <paramref name="minItemBytes"/>).</summary>
        public int Count(int minItemBytes)
        {
            var count = Int32();
            if (count < 0)
                throw new LogCorruptionException($"An offsets value has a negative count ({count}).");
            Need((long)count * minItemBytes);
            return count;
        }

        public byte[]? Bytes()
        {
            var length = Int32();
            if (length < -1)
                throw new LogCorruptionException($"An offsets value has a length of {length}.");
            if (length == -1)
                return null;
            Need(length);
            var bytes = _value.Slice(Position, length).ToArray();
            Position += length;
            return bytes;
        }

        public StoredCause Cause()
        {
            var kind = Byte() switch
            {
                1 => FailureKind.Nack,
                2 => FailureKind.VisibilityTimeout,
                3 => FailureKind.Expired,
                var other => throw new LogCorruptionException($"A cause has reason {other}."),
            };
            var attempts = Int32();
            var at = Int64();
            var detail = Bytes();
            return new StoredCause(kind, attempts, at, detail is null ? null : Encoding.UTF8.GetString(detail));
        }
    }
}
