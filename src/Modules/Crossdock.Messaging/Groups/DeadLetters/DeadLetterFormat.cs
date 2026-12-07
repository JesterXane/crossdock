using System.Buffers.Binary;
using System.Text;
using Crossdock.Messaging.Storage;

namespace Crossdock.Messaging.Groups.DeadLetters;

/// <summary>Everything the reserved headers of a dead letter say.</summary>
internal sealed record DeadLetterHeaders(
    Guid Id,
    FailureKind Reason,
    string? Detail,
    int Attempts,
    Guid GroupId,
    Guid SourceTopicId,
    Guid SourcePartitionId,
    long SourceOffset,
    long SourceTimestamp,
    string? RoutingKey,
    Guid? RedriveActionId);

/// <summary>A dead letter as read from a DLQ: the original message (reserved headers stripped) and the reserved headers.</summary>
internal sealed record DecodedDeadLetter(long DlqOffset, long DeadLetteredAtMs, LogRecord Original, DeadLetterHeaders Headers);

/// <summary>
/// A dead letter is a record of the subscription's dead-letter queue (a hidden MSG 2 topic): the original record's key, value
/// and headers, then a block of reserved headers, in this order (<c>?</c>: only when there is one).
/// <code>
/// header                  encoding
/// __dlq.version           1 byte: 1
/// __dlq.id                16 bytes: the dead letter's id (UUIDv7, RFC 4122 byte order)
/// __dlq.reason            UTF-8: NACK, VISIBILITY_TIMEOUT or (MSG 7) EXPIRED
/// __dlq.reason.detail ?   UTF-8: the nack's reason
/// __dlq.attempts          int32, big-endian: the failed attempts
/// __dlq.group             16 bytes: messaging_consumer_groups.Id
/// __dlq.source.topic      16 bytes: messaging_topics.Id of the topic (or queue topic) read
/// __dlq.source.partition  16 bytes: messaging_partitions.Id
/// __dlq.source.offset     int64, big-endian
/// __dlq.source.timestamp  int64, big-endian, Unix ms: the original record's timestamp
/// __dlq.routing-key ?     UTF-8: a queue message's routing key
/// __dlq.redrive ?         16 bytes: the redrive (its audit action id) this letter failed in again
/// </code>
/// The record's timestamp is the time it was dead-lettered, so a time range is found with the DLQ's time index. For a queue,
/// the original is the message its pointer pointed at (a copy: it outlives the queue's consumed retention). The reserved
/// block starts at the last <c>__dlq.version</c> header; a redrive strips it, so a member gets the original record again.
/// </summary>
internal static class DeadLetterFormat
{
    public const string Prefix = "__dlq.";
    public const string Version = Prefix + "version";
    public const string Id = Prefix + "id";
    public const string Reason = Prefix + "reason";
    public const string ReasonDetail = Prefix + "reason.detail";
    public const string Attempts = Prefix + "attempts";
    public const string Group = Prefix + "group";
    public const string SourceTopic = Prefix + "source.topic";
    public const string SourcePartition = Prefix + "source.partition";
    public const string SourceOffset = Prefix + "source.offset";
    public const string SourceTimestamp = Prefix + "source.timestamp";
    public const string RoutingKey = Prefix + "routing-key";
    public const string Redrive = Prefix + "redrive";

    public const byte FormatVersion = 1;
    public const string NackCode = "NACK";
    public const string VisibilityTimeoutCode = "VISIBILITY_TIMEOUT";

    /// <summary>MSG 7: its time to live ran out before the group delivered it.</summary>
    public const string ExpiredCode = "EXPIRED";

    public static string Code(FailureKind kind) => kind switch
    {
        FailureKind.Nack => NackCode,
        FailureKind.VisibilityTimeout => VisibilityTimeoutCode,
        FailureKind.Expired => ExpiredCode,
        _ => throw new ArgumentOutOfRangeException(nameof(kind), kind, null),
    };

    public static FailureKind ParseCode(string code) => code switch
    {
        NackCode => FailureKind.Nack,
        VisibilityTimeoutCode => FailureKind.VisibilityTimeout,
        ExpiredCode => FailureKind.Expired,
        _ => throw new LogCorruptionException($"'{code}' is not a dead-letter reason."),
    };

    /// <summary>The DLQ record for <paramref name="original"/>, dead-lettered at <paramref name="atMs"/>.</summary>
    public static AppendRecord Build(LogRecord original, DeadLetterHeaders h, long atMs)
    {
        var headers = new List<RecordHeader>(original.Headers.Count + 12);
        headers.AddRange(original.Headers);
        headers.Add(new RecordHeader(Version, [FormatVersion]));
        headers.Add(new RecordHeader(Id, GuidBytes(h.Id)));
        headers.Add(new RecordHeader(Reason, Encoding.UTF8.GetBytes(Code(h.Reason))));
        if (h.Detail is not null)
            headers.Add(new RecordHeader(ReasonDetail, Encoding.UTF8.GetBytes(h.Detail)));
        headers.Add(new RecordHeader(Attempts, Int32Bytes(h.Attempts)));
        headers.Add(new RecordHeader(Group, GuidBytes(h.GroupId)));
        headers.Add(new RecordHeader(SourceTopic, GuidBytes(h.SourceTopicId)));
        headers.Add(new RecordHeader(SourcePartition, GuidBytes(h.SourcePartitionId)));
        headers.Add(new RecordHeader(SourceOffset, Int64Bytes(h.SourceOffset)));
        headers.Add(new RecordHeader(SourceTimestamp, Int64Bytes(h.SourceTimestamp)));
        if (h.RoutingKey is not null)
            headers.Add(new RecordHeader(RoutingKey, Encoding.UTF8.GetBytes(h.RoutingKey)));
        if (h.RedriveActionId is { } redrive)
            headers.Add(new RecordHeader(Redrive, GuidBytes(redrive)));
        return new AppendRecord(original.Key, original.Value, atMs, headers);
    }

    /// <summary>Splits a DLQ record into the original record and its reserved headers.</summary>
    public static DecodedDeadLetter Decode(LogRecord record)
    {
        var start = -1;
        for (var i = record.Headers.Count - 1; i >= 0; i--)
        {
            if (record.Headers[i].Key == Version)
            {
                start = i;
                break;
            }
        }

        if (start < 0)
            throw new LogCorruptionException($"Dead-letter record {record.Offset} has no {Version} header.");
        var block = record.Headers.Skip(start).ToDictionary(h => h.Key, h => h.Value, StringComparer.Ordinal);
        if (block[Version] is not [FormatVersion])
            throw new LogCorruptionException($"Dead-letter record {record.Offset} has an unknown format version.");

        var headers = new DeadLetterHeaders(
            ReadGuid(block, Id, record.Offset),
            ParseCode(ReadText(block, Reason, record.Offset)),
            block.TryGetValue(ReasonDetail, out var detail) && detail is not null ? Encoding.UTF8.GetString(detail) : null,
            BinaryPrimitives.ReadInt32BigEndian(ReadFixed(block, Attempts, 4, record.Offset)),
            ReadGuid(block, Group, record.Offset),
            ReadGuid(block, SourceTopic, record.Offset),
            ReadGuid(block, SourcePartition, record.Offset),
            BinaryPrimitives.ReadInt64BigEndian(ReadFixed(block, SourceOffset, 8, record.Offset)),
            BinaryPrimitives.ReadInt64BigEndian(ReadFixed(block, SourceTimestamp, 8, record.Offset)),
            block.TryGetValue(RoutingKey, out var routing) && routing is not null ? Encoding.UTF8.GetString(routing) : null,
            block.ContainsKey(Redrive) ? ReadGuid(block, Redrive, record.Offset) : null);
        var original = new LogRecord(headers.SourceOffset, headers.SourceTimestamp, record.Key, record.Value, [.. record.Headers.Take(start)]);
        return new DecodedDeadLetter(record.Offset, record.Timestamp, original, headers);
    }

    /// <summary>The <c>__dlq.id</c> of a DLQ record, without decoding the rest; null when it has none.</summary>
    public static Guid? IdOf(LogRecord record)
    {
        for (var i = record.Headers.Count - 1; i >= 0; i--)
        {
            if (record.Headers[i].Key == Id && record.Headers[i].Value is { Length: 16 } bytes)
                return new Guid(bytes, bigEndian: true);
        }

        return null;
    }

    private static byte[] GuidBytes(Guid value)
    {
        var bytes = new byte[16];
        value.TryWriteBytes(bytes, bigEndian: true, out _);
        return bytes;
    }

    private static byte[] Int32Bytes(int value)
    {
        var bytes = new byte[4];
        BinaryPrimitives.WriteInt32BigEndian(bytes, value);
        return bytes;
    }

    private static byte[] Int64Bytes(long value)
    {
        var bytes = new byte[8];
        BinaryPrimitives.WriteInt64BigEndian(bytes, value);
        return bytes;
    }

    private static byte[] ReadFixed(Dictionary<string, byte[]?> block, string name, int size, long offset) =>
        block.TryGetValue(name, out var value) && value is not null && value.Length == size
            ? value
            : throw new LogCorruptionException($"Dead-letter record {offset} has no {size}-byte {name} header.");

    private static Guid ReadGuid(Dictionary<string, byte[]?> block, string name, long offset) => new(ReadFixed(block, name, 16, offset), bigEndian: true);

    private static string ReadText(Dictionary<string, byte[]?> block, string name, long offset) =>
        block.TryGetValue(name, out var value) && value is not null
            ? Encoding.UTF8.GetString(value)
            : throw new LogCorruptionException($"Dead-letter record {offset} has no {name} header.");
}
