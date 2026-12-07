using System.Buffers.Binary;
using System.Text;
using Crossdock.Messaging.Storage;

namespace Crossdock.Messaging.Exchanges.StoreOnce;

/// <summary>Where a pointer points: a record of a partition of an exchange log.</summary>
internal readonly record struct ExchangePosition(Guid PartitionId, long Offset);

/// <summary>
/// The value of a pointer record: 25 bytes, big-endian.
/// <code>
/// offset size field
///      0    1 version                1
///      1   16 exchange log partition  the partition's Guid, RFC 4122 byte order (big-endian)
///     17    8 offset                 int64: the message's offset in that partition
/// </code>
/// A pointer record is a record of a pointer batch (batch attribute bit 15, <see cref="RecordBatch.PointerBatch"/>), with
/// the message's key (copied, so the queue keeps per-key order and hash routing), the message's timestamp (so the queue's
/// age retention works) and no headers but the broker's (MSG 7: <c>__lane</c>, <c>__ttl.expires-at</c>; MSG 8:
/// <c>__rpc.correlation-id</c>). Encoded and decoded by this code only.
/// </summary>
internal static class PointerRecord
{
    public const byte Version = 1;
    public const int Size = 25;

    public static byte[] Encode(ExchangePosition position)
    {
        var bytes = new byte[Size];
        bytes[0] = Version;
        if (!position.PartitionId.TryWriteBytes(bytes.AsSpan(1, 16), bigEndian: true, out _))
            throw new InvalidOperationException("A Guid is 16 bytes.");
        BinaryPrimitives.WriteInt64BigEndian(bytes.AsSpan(17), position.Offset);
        return bytes;
    }

    public static ExchangePosition Decode(ReadOnlySpan<byte> value)
    {
        if (value.Length != Size || value[0] != Version)
            throw new LogCorruptionException($"A pointer record is {Size} bytes starting with version {Version}; this one is {value.Length} bytes.");
        return new ExchangePosition(new Guid(value.Slice(1, 16), bigEndian: true), BinaryPrimitives.ReadInt64BigEndian(value[17..]));
    }

    /// <summary>
    /// The pointer to append to a queue for a message stored at <paramref name="position"/>. MSG 7: a pointer into a queue with
    /// lanes may carry <c>__lane</c>, and the queue's topic stamps <c>__ttl.expires-at</c> when a TTL applies. MSG 8: a
    /// request's pointer carries <c>__rpc.correlation-id</c>.
    /// </summary>
    public static AppendRecord For(ExchangePosition position, byte[]? key, long timestamp, IReadOnlyList<RecordHeader>? headers = null) =>
        new(key, Encode(position), timestamp, headers);

    /// <summary>
    /// The size of the pointer's batch, to check it fits a queue segment before the message is stored: with room for the
    /// MSG 7 headers it may carry (a lane and an expiry) and the MSG 8 one (a request's correlation id).
    /// </summary>
    public static int BatchSize(byte[]? key, long timestamp) =>
        RecordBatch.SizeOf([new LogRecord(0, timestamp, key, new byte[Size],
            [new RecordHeader(Scheduling.ReservedHeaders.Lane, [0]), new RecordHeader(Scheduling.ReservedHeaders.ExpiresAt, new byte[8]),
                new RecordHeader(RequestReply.RpcHeaders.CorrelationId, new byte[16])])]);
}

/// <summary>
/// The batch a store-once delivery appends to the exchange log, its commit point: three records at consecutive offsets.
/// <list type="number">
/// <item>The message as published: key, value, headers and timestamp untouched; attributes 0.</item>
/// <item>The routing key: attributes bit 1 (<see cref="RecordAttributes.RoutingKey"/>), no key, the UTF-8 routing key as value.</item>
/// <item>The manifest: attributes bit 0 (<see cref="RecordAttributes.Manifest"/>), no key, value = version (1 byte, 1),
/// count (int32), then the destination queue ids (16 bytes each, RFC 4122 byte order).</item>
/// </list>
/// Readers of the exchange log skip the reserved records (attributes bit 0 or 1).
/// </summary>
internal static class DeliveryBatch
{
    public const byte ManifestVersion = 1;

    public static IReadOnlyList<AppendRecord> Build(AppendRecord message, long timestamp, string routingKey, IReadOnlyList<Guid> queues) =>
    [
        message with { Timestamp = timestamp, Attributes = RecordAttributes.None },
        new AppendRecord(null, Encoding.UTF8.GetBytes(routingKey), timestamp, null, RecordAttributes.RoutingKey),
        new AppendRecord(null, EncodeManifest(queues), timestamp, null, RecordAttributes.Manifest),
    ];

    public static byte[] EncodeManifest(IReadOnlyList<Guid> queues)
    {
        var bytes = new byte[5 + (16 * queues.Count)];
        bytes[0] = ManifestVersion;
        BinaryPrimitives.WriteInt32BigEndian(bytes.AsSpan(1), queues.Count);
        for (var i = 0; i < queues.Count; i++)
            queues[i].TryWriteBytes(bytes.AsSpan(5 + (16 * i), 16), bigEndian: true, out _);
        return bytes;
    }

    public static IReadOnlyList<Guid> DecodeManifest(ReadOnlySpan<byte> value)
    {
        if (value.Length < 5 || value[0] != ManifestVersion)
            throw new LogCorruptionException("A delivery manifest starts with version 1 and a count.");
        var count = BinaryPrimitives.ReadInt32BigEndian(value[1..]);
        if (count < 0 || value.Length != 5 + (16L * count))
            throw new LogCorruptionException($"A delivery manifest of {count} queues has the wrong length ({value.Length} bytes).");
        var queues = new Guid[count];
        for (var i = 0; i < count; i++)
            queues[i] = new Guid(value.Slice(5 + (16 * i), 16), bigEndian: true);
        return queues;
    }

    public static string DecodeRoutingKey(byte[]? value) => value is null ? "" : Encoding.UTF8.GetString(value);
}

/// <summary>
/// The file <c>delivered-offset-checkpoint</c> in an exchange log partition's directory: every delivery below this offset
/// has all its pointers. 8-byte offset (big-endian) + CRC32C of it, written to a temporary file, synced and renamed (like the
/// cleaner checkpoint). Recovery starts from it.
/// </summary>
internal static class DeliveryCheckpoint
{
    public const string FileName = "delivered-offset-checkpoint";

    /// <summary>The checkpoint, or null when there is none or it does not check out (recovery then reads the whole log).</summary>
    public static long? Read(string directory)
    {
        var path = Path.Combine(directory, FileName);
        if (!File.Exists(path))
            return null;
        var bytes = File.ReadAllBytes(path);
        if (bytes.Length != 12 || Crc32C.Compute(bytes.AsSpan(0, 8)) != BinaryPrimitives.ReadUInt32BigEndian(bytes.AsSpan(8)))
            return null;
        return BinaryPrimitives.ReadInt64BigEndian(bytes);
    }

    public static void Write(string directory, long offset)
    {
        var bytes = new byte[12];
        BinaryPrimitives.WriteInt64BigEndian(bytes, offset);
        BinaryPrimitives.WriteUInt32BigEndian(bytes.AsSpan(8), Crc32C.Compute(bytes.AsSpan(0, 8)));
        var path = Path.Combine(directory, FileName);
        var temp = path + ".tmp";
        using (var stream = new FileStream(temp, FileMode.Create, FileAccess.Write))
        {
            stream.Write(bytes);
            stream.Flush(flushToDisk: true);
        }

        File.Move(temp, path, overwrite: true);
    }
}
