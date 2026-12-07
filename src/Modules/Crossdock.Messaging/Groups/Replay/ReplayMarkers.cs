using System.Buffers.Binary;
using System.Text;
using Crossdock.Messaging.Data.Entities;
using Crossdock.Messaging.Groups.Offsets;
using Crossdock.Messaging.Storage;

namespace Crossdock.Messaging.Groups.Replay;

/// <summary>A dead letter a rewind superseded, as its marker keeps it: the letter's source topic and id.</summary>
internal readonly record struct SupersededId(Guid SourceTopicId, Guid DeadLetterId);

/// <summary>
/// A rewind that happened (its new snapshots are in <c>__consumer_offsets</c>), with everything its audit needs: written in
/// the same record batch as the snapshots, tombstoned once the audit is written. <see cref="TimeMs"/> is set for a rewind
/// to a time.
/// </summary>
internal sealed record RewindMarker(
    Guid ActionId, string Actor, long AtMs, Guid GroupId, Guid TopicId, string TargetCode, long? TimeMs,
    IReadOnlyList<PartitionRewound> Partitions, IReadOnlyList<Guid> Waiting, IReadOnlyList<SupersededId> Superseded)
{
    public OffsetKey Key => ReplayMarkers.RewindKey(GroupId, TopicId);
}

/// <summary>
/// A promotion that happened (the switch is in <c>__consumer_offsets</c>), with what its database step and audit need:
/// written in the same record batch as the switch, tombstoned once the database step is committed.
/// </summary>
internal sealed record PromotionMarker(Guid ActionId, string Actor, long AtMs, Guid ShadowGroupId, Guid LiveGroupId, long DrainTimeoutMs, int LeasesRevoked)
{
    public OffsetKey Key => ReplayMarkers.PromotionKey(ShadowGroupId, LiveGroupId);
}

/// <summary>
/// The values of the MSG 6 marker records of <c>__consumer_offsets</c> (types 3 and 4; the key is the usual 34 bytes, see
/// <see cref="OffsetRecord"/>). Big-endian; Guids in RFC 4122 byte order; strings as an int32 byte length and UTF-8.
/// <code>
/// type 3 value (rewind pending), version 1
///      1 value version       1
///     16 rewind action id    messaging_group_actions.Id of its REWOUND action
///      8 at                  int64, Unix ms
///    4+n actor               the actor of the rewind command
///      1 target              1 = offsets, 2 = earliest, 3 = latest, 4 = time
///      8 time                int64, Unix ms; only when the target is a time
///      4 partition count p   int32
///   48 p partitions          p × (partition id 16, from committed int64, to offset int64, stragglers skipped int32,
///                                 retries cleared int32, parks cleared int32)
///      4 waiting count w     int32
///   16 w waiting partitions  partition ids
///      4 superseded count s  int32
///   32 s superseded letters  s × (source topic id 16, dead-letter id 16)
///
/// type 4 value (promotion), version 1
///      1 value version       1
///     16 promotion action id messaging_group_actions.Id of its PROMOTED action
///      8 at                  int64, Unix ms
///    4+n actor               the actor of the promote command
///      8 drain timeout       int64, ms
///      4 leases revoked      int32
/// </code>
/// </summary>
internal static class ReplayMarkers
{
    public const byte Version = 1;

    private static readonly string[] Targets = [ReplayCodes.Offsets, ReplayCodes.Earliest, ReplayCodes.Latest, ReplayCodes.Time];

    public static OffsetKey RewindKey(Guid groupId, Guid topicId) => new(groupId, topicId, OffsetRecord.RewindPendingType);

    public static OffsetKey PromotionKey(Guid shadowGroupId, Guid liveGroupId) => new(shadowGroupId, liveGroupId, OffsetRecord.PromotionType);

    public static byte[] Encode(RewindMarker marker)
    {
        var w = new Writer();
        w.Byte(Version);
        w.Guid(marker.ActionId);
        w.Int64(marker.AtMs);
        w.Text(marker.Actor);
        var target = Array.IndexOf(Targets, marker.TargetCode);
        if (target < 0)
            throw new ArgumentException($"Unknown rewind target {marker.TargetCode}.", nameof(marker));
        w.Byte((byte)(target + 1));
        if (marker.TargetCode == ReplayCodes.Time)
            w.Int64(marker.TimeMs ?? throw new ArgumentException("A rewind to a time has a time.", nameof(marker)));
        w.Int32(marker.Partitions.Count);
        foreach (var p in marker.Partitions)
        {
            w.Guid(p.PartitionId);
            w.Int64(p.FromCommitted);
            w.Int64(p.ToOffset);
            w.Int32(p.StragglersSkipped);
            w.Int32(p.RetriesCleared);
            w.Int32(p.ParksCleared);
        }

        w.Int32(marker.Waiting.Count);
        foreach (var id in marker.Waiting)
            w.Guid(id);
        w.Int32(marker.Superseded.Count);
        foreach (var s in marker.Superseded)
        {
            w.Guid(s.SourceTopicId);
            w.Guid(s.DeadLetterId);
        }

        return w.ToArray();
    }

    public static RewindMarker DecodeRewind(OffsetKey key, ReadOnlySpan<byte> value)
    {
        var r = new Reader(value);
        r.Expect(Version);
        var actionId = r.Guid();
        var at = r.Int64();
        var actor = r.Text();
        var targetByte = r.Byte();
        if (targetByte is < 1 or > 4)
            throw new LogCorruptionException($"A rewind marker has target {targetByte}.");
        var target = Targets[targetByte - 1];
        long? time = target == ReplayCodes.Time ? r.Int64() : null;
        var partitions = new List<PartitionRewound>();
        var p = r.Count(48);
        for (var i = 0; i < p; i++)
            partitions.Add(new PartitionRewound(r.Guid(), r.Int64(), r.Int64(), time, r.Int32(), r.Int32(), r.Int32()));
        var waiting = new List<Guid>();
        var w = r.Count(16);
        for (var i = 0; i < w; i++)
            waiting.Add(r.Guid());
        var superseded = new List<SupersededId>();
        var s = r.Count(32);
        for (var i = 0; i < s; i++)
            superseded.Add(new SupersededId(r.Guid(), r.Guid()));
        r.End();
        return new RewindMarker(actionId, actor, at, key.GroupId, key.PartitionId, target, time, partitions, waiting, superseded);
    }

    public static byte[] Encode(PromotionMarker marker)
    {
        var w = new Writer();
        w.Byte(Version);
        w.Guid(marker.ActionId);
        w.Int64(marker.AtMs);
        w.Text(marker.Actor);
        w.Int64(marker.DrainTimeoutMs);
        w.Int32(marker.LeasesRevoked);
        return w.ToArray();
    }

    public static PromotionMarker DecodePromotion(OffsetKey key, ReadOnlySpan<byte> value)
    {
        var r = new Reader(value);
        r.Expect(Version);
        var actionId = r.Guid();
        var at = r.Int64();
        var actor = r.Text();
        var drainTimeoutMs = r.Int64();
        var leasesRevoked = r.Int32();
        r.End();
        return new PromotionMarker(actionId, actor, at, key.GroupId, key.PartitionId, drainTimeoutMs, leasesRevoked);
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

        public void Text(string value)
        {
            var bytes = Encoding.UTF8.GetBytes(value);
            Int32(bytes.Length);
            _stream.Write(bytes);
        }

        public byte[] ToArray() => _stream.ToArray();
    }

    private ref struct Reader(ReadOnlySpan<byte> value)
    {
        private readonly ReadOnlySpan<byte> _value = value;
        private int _position;

        private readonly void Need(long bytes)
        {
            if (bytes < 0 || _position + bytes > _value.Length)
                throw new LogCorruptionException($"An offsets marker ends early: {bytes} more bytes are needed at byte {_position} of {_value.Length}.");
        }

        public void Expect(byte version)
        {
            var found = Byte();
            if (found != version)
                throw new LogCorruptionException($"An offsets marker has version {version}, not {found}.");
        }

        public readonly void End()
        {
            if (_position != _value.Length)
                throw new LogCorruptionException($"An offsets marker has {_value.Length - _position} bytes after its last field.");
        }

        public byte Byte()
        {
            Need(1);
            return _value[_position++];
        }

        public int Int32()
        {
            Need(4);
            var v = BinaryPrimitives.ReadInt32BigEndian(_value[_position..]);
            _position += 4;
            return v;
        }

        public long Int64()
        {
            Need(8);
            var v = BinaryPrimitives.ReadInt64BigEndian(_value[_position..]);
            _position += 8;
            return v;
        }

        public Guid Guid()
        {
            Need(16);
            var v = new Guid(_value.Slice(_position, 16), bigEndian: true);
            _position += 16;
            return v;
        }

        public int Count(int minItemBytes)
        {
            var count = Int32();
            if (count < 0)
                throw new LogCorruptionException($"An offsets marker has a negative count ({count}).");
            Need((long)count * minItemBytes);
            return count;
        }

        public string Text()
        {
            var length = Count(1);
            var text = Encoding.UTF8.GetString(_value.Slice(_position, length));
            _position += length;
            return text;
        }
    }
}
