using System.Buffers.Binary;
using System.Text;
using Crossdock.Messaging.Scheduling;
using Crossdock.Messaging.Storage;

namespace Crossdock.Messaging.RequestReply;

/// <summary>
/// A cancelled request as the cancel log keeps it: everything its CANCELLED audit row needs, so a crash between the log and
/// the row loses nothing, and its deadline, after which the entry is no longer needed (the request has expired).
/// </summary>
internal sealed record CancelEntry(
    Guid CorrelationId, long DeadlineMs, long CancelledAtMs, string Actor, Guid InboxId, TargetKind TargetKind, Guid TargetId, long TimeoutMs);

/// <summary>
/// The cancel log (MSG 8): the hidden, compacted topic <c>__rpc.cancels</c>. Each record is keyed by the request's
/// correlation id (16 bytes, RFC 9562 order), so compaction keeps only its latest record; once the request's deadline
/// passes, the broker appends a tombstone (no value) for the key, and compaction removes it.
/// <code>
/// value, version 1 (big-endian)
/// offset size field
///      0    1 version              1
///      1    8 deadline             int64 Unix ms: the request's expiry
///      9    8 cancelled at         int64 Unix ms, the broker's clock
///     17   16 inbox id             the requester's inbox incarnation (RFC 9562 order)
///     33    1 target kind          1 topic, 2 queue, 3 exchange
///     34   16 target id            messaging_topics.Id, messaging_queues.Id or messaging_exchanges.Id
///     50    8 timeout              int64 milliseconds
///     58    n actor                UTF-8, the rest of the value: who cancelled it
/// </code>
/// No headers. Encoded and decoded by this code only.
/// </summary>
internal static class CancelLogFormat
{
    public const byte Version = 1;
    public const int FixedSize = 58;

    public static AppendRecord Record(CancelEntry entry)
    {
        var actor = Encoding.UTF8.GetBytes(entry.Actor);
        var value = new byte[FixedSize + actor.Length];
        value[0] = Version;
        BinaryPrimitives.WriteInt64BigEndian(value.AsSpan(1), entry.DeadlineMs);
        BinaryPrimitives.WriteInt64BigEndian(value.AsSpan(9), entry.CancelledAtMs);
        entry.InboxId.TryWriteBytes(value.AsSpan(17, 16), bigEndian: true, out _);
        value[33] = (byte)entry.TargetKind;
        entry.TargetId.TryWriteBytes(value.AsSpan(34, 16), bigEndian: true, out _);
        BinaryPrimitives.WriteInt64BigEndian(value.AsSpan(50), entry.TimeoutMs);
        actor.CopyTo(value.AsSpan(FixedSize));
        return new AppendRecord(RpcHeaders.EncodeGuid(entry.CorrelationId), value, entry.CancelledAtMs);
    }

    /// <summary>The tombstone that ends an entry once its request's deadline has passed.</summary>
    public static AppendRecord Tombstone(Guid correlationId, long atMs) => new(RpcHeaders.EncodeGuid(correlationId), null, atMs);

    /// <summary>The correlation id of a record's key.</summary>
    public static Guid KeyOf(LogRecord record) =>
        record.Key is { Length: 16 } key ? new Guid(key, bigEndian: true) : throw new LogCorruptionException($"A cancel-log record at offset {record.Offset} has no 16-byte key.");

    public static CancelEntry Decode(LogRecord record)
    {
        var id = KeyOf(record);
        if (record.Value is not { } value || value.Length < FixedSize || value[0] != Version)
            throw new LogCorruptionException($"The cancel-log record at offset {record.Offset} is not a version {Version} entry.");
        var kind = (TargetKind)value[33];
        if (!Enum.IsDefined(kind))
            throw new LogCorruptionException($"The cancel-log record at offset {record.Offset} has target kind {value[33]}.");
        return new CancelEntry(
            id,
            BinaryPrimitives.ReadInt64BigEndian(value.AsSpan(1)),
            BinaryPrimitives.ReadInt64BigEndian(value.AsSpan(9)),
            Encoding.UTF8.GetString(value.AsSpan(FixedSize)),
            new Guid(value.AsSpan(17, 16), bigEndian: true),
            kind,
            new Guid(value.AsSpan(34, 16), bigEndian: true),
            BinaryPrimitives.ReadInt64BigEndian(value.AsSpan(50)));
    }
}

/// <summary>Reads a partition log from an offset to its end, skipping the broker's reserved records.</summary>
internal static class LogScan
{
    public static IEnumerable<LogRecord> ReadAll(PartitionLog partition, long from = 0)
    {
        var offset = Math.Max(from, partition.LogStartOffset);
        while (offset < partition.LogEndOffset)
        {
            var read = partition.Read(offset);
            if (read.IsFailure)
            {
                if (read.Error.LogStartOffset > offset)
                {
                    offset = read.Error.LogStartOffset;
                    continue;
                }

                yield break;
            }

            foreach (var record in read.Value.Records)
            {
                if (record.Offset >= offset && !record.IsReserved)
                    yield return record;
            }

            if (read.Value.NextOffset <= offset)
                yield break;
            offset = read.Value.NextOffset;
        }
    }
}
