using System.Buffers.Binary;
using Crossdock.Messaging.Storage;

namespace Crossdock.Messaging.Groups.Shadows;

/// <summary>
/// The records of the result topics (MSG 6). One record per result a handler emitted:
/// <code>
/// key (41 bytes, big-endian; Guids in RFC 4122 byte order)
/// offset size field
///      0    1 key version     1
///      1   16 topic id        messaging_topics.Id of the source message's topic (of its source topic for a redriven letter)
///     17   16 partition id    messaging_partitions.Id of the source message
///     33    8 offset          int64: the source message's offset
///
/// value     the result's value (null allowed)
/// headers   the handler's headers, in order, then __result.key: the result's key (a null header value is a null key)
/// timestamp when the result was emitted (Unix ms): the comparison's latency
/// </code>
/// A handler's own headers may not start with <c>__result.</c>.
/// </summary>
internal static class ResultRecords
{
    public const byte KeyVersion = 1;
    public const int KeySize = 41;
    public const string ReservedHeaderPrefix = "__result.";
    public const string KeyHeader = ReservedHeaderPrefix + "key";

    public static byte[] EncodeKey(SourcePosition source)
    {
        var bytes = new byte[KeySize];
        bytes[0] = KeyVersion;
        source.TopicId.TryWriteBytes(bytes.AsSpan(1, 16), bigEndian: true, out _);
        source.PartitionId.TryWriteBytes(bytes.AsSpan(17, 16), bigEndian: true, out _);
        BinaryPrimitives.WriteInt64BigEndian(bytes.AsSpan(33, 8), source.Offset);
        return bytes;
    }

    public static SourcePosition DecodeKey(ReadOnlySpan<byte> key)
    {
        if (key.Length != KeySize || key[0] != KeyVersion)
            throw new LogCorruptionException($"A result key is {KeySize} bytes starting with version {KeyVersion}; this one is {key.Length} bytes.");
        return new SourcePosition(
            new Guid(key.Slice(1, 16), bigEndian: true), new Guid(key.Slice(17, 16), bigEndian: true), BinaryPrimitives.ReadInt64BigEndian(key.Slice(33, 8)));
    }

    /// <summary>True when no header of the handler's uses the reserved prefix.</summary>
    public static bool HeadersAllowed(IReadOnlyList<RecordHeader>? headers) =>
        headers is null || headers.All(h => !h.Key.StartsWith(ReservedHeaderPrefix, StringComparison.Ordinal));

    public static AppendRecord Encode(SourcePosition source, byte[]? key, byte[]? value, IReadOnlyList<RecordHeader>? headers, long emittedAtMs) =>
        new(EncodeKey(source), value, emittedAtMs, [.. headers ?? [], new RecordHeader(KeyHeader, key)]);

    public static HandlerResult Decode(LogRecord record)
    {
        var source = DecodeKey(record.Key ?? throw new LogCorruptionException($"Result record {record.Offset} has no key."));
        var keyHeader = record.Headers.LastOrDefault(h => h.Key == KeyHeader)
            ?? throw new LogCorruptionException($"Result record {record.Offset} has no {KeyHeader} header.");
        var headers = record.Headers.Where(h => !h.Key.StartsWith(ReservedHeaderPrefix, StringComparison.Ordinal)).ToList();
        return new HandlerResult(source, keyHeader.Value, record.Value, headers, record.Timestamp);
    }
}
