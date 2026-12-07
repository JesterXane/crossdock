using System.Buffers.Binary;
using System.Text;
using Crossdock.Messaging.Groups.Priority;
using Crossdock.Messaging.Storage;

namespace Crossdock.Messaging.Scheduling;

/// <summary>What a scheduled message is published to when it is due.</summary>
internal enum TargetKind : byte
{
    /// <summary>A topic, by id.</summary>
    Topic = 1,

    /// <summary>A queue, by id: published through the default exchange with the queue's name as routing key.</summary>
    Queue = 2,

    /// <summary>An exchange, by id: routed with the bindings that exist when it is due.</summary>
    Exchange = 3,
}

/// <summary>The kinds of record in the delay log.</summary>
internal enum DelayRecordType : byte
{
    /// <summary>A scheduled message, waiting (key: the schedule id).</summary>
    Schedule = 1,

    /// <summary>A release about to publish (key: the schedule id and 0x01): where the target's partitions ended before it.</summary>
    Intent = 2,

    /// <summary>A tombstone of the schedule id: the message was released (or its release failed).</summary>
    Released = 3,

    /// <summary>A tombstone of the schedule id: the message was cancelled.</summary>
    Cancelled = 4,
}

/// <summary>A scheduled message as the delay log holds it.</summary>
internal sealed record ScheduledEnvelope(
    Guid Id,
    TargetKind Kind,
    Guid TargetId,
    long DueMs,
    byte[]? Key,
    byte[]? Value,
    IReadOnlyList<RecordHeader> Headers,
    long? Timestamp,
    string? RoutingKey,
    long? TtlMs,
    PriorityLane? Lane,
    string Actor)
{
    /// <summary>When it was scheduled (the delay record's timestamp, stamped by the broker).</summary>
    public long ScheduledAtMs { get; init; }
}

/// <summary>Where a release found a target partition's end before publishing: recovery looks for the marker from there.</summary>
internal readonly record struct PartitionEnd(Guid PartitionId, long EndOffset);

/// <summary>A release intent: the target topic (a topic, or an exchange's log) and the ends of its partitions.</summary>
internal sealed record ReleaseIntent(Guid ScheduleId, Guid TargetTopicId, IReadOnlyList<PartitionEnd> Ends);

/// <summary>
/// How a scheduled message ended, as its tombstone says: released (with the failure, when its publish failed) or cancelled,
/// by whom and when, with what the SCHEDULED audit row needs (so a crash cannot lose it).
/// </summary>
internal sealed record DelayOutcome(
    Guid Id, DelayRecordType Type, string Actor, long AtMs, string? Failure, TargetKind Kind, Guid TargetId, long DueMs,
    string ScheduledBy, long ScheduledAtMs, Guid DelayPartitionId, long DelayOffset);

/// <summary>
/// The delay log (MSG 7): the hidden, compacted topic <c>__delay</c> where scheduled messages wait. Every record is keyed by
/// its schedule id (16 bytes, UUIDv7), so compaction keeps only the latest record of each message.
/// <code>
/// record      key                value                        reserved headers (after the original headers, in order)
/// schedule    schedule id        the message's value          __delay.version (1 byte: 1), __delay.record (1 byte: 1),
///                                (empty for a tombstone)      __delay.target.kind (UTF-8: TOPIC, QUEUE or EXCHANGE),
///                                                             __delay.target (16 bytes: the target's id), __delay.due
///                                                             (int64 Unix ms), __delay.key ?, __delay.timestamp ? (int64),
///                                                             __delay.routing-key ? (UTF-8, exchange targets),
///                                                             __delay.ttl ? (int64 ms), __delay.lane ? (1 byte),
///                                                             __delay.tombstone ? (empty: the message's value is null),
///                                                             __delay.actor (UTF-8)
/// intent      id + 0x01          version (1), target topic    __delay.version, __delay.record (2)
///                                id (16), count (int32), then
///                                (partition id 16, end int64)
/// intent done id + 0x01          null (a tombstone)           __delay.version, __delay.record (2)
/// released    schedule id        null (a tombstone)           __delay.version, __delay.record (3), __delay.target.kind,
/// cancelled                                                   __delay.target, __delay.due, __delay.actor (who ended it),
///                                                             __delay.scheduled-by, __delay.scheduled-at (int64),
///                                                             __delay.position (24 bytes: delay partition id, offset),
///                                                             __delay.failure ? (UTF-8: why a release failed)
/// </code>
/// The record's timestamp is when it was written (the broker's clock). A released message carries
/// <c>__delay.released-from</c> (24 bytes: the delay partition id, RFC 4122 byte order, and the schedule record's offset,
/// int64 big-endian) in its target: recovery finds it there, so a crash mid-release never publishes it twice.
/// </summary>
internal static class DelayFormat
{
    public const string Prefix = "__delay.";
    public const string Version = Prefix + "version";
    public const string Record = Prefix + "record";
    public const string TargetKindHeader = Prefix + "target.kind";
    public const string Target = Prefix + "target";
    public const string Due = Prefix + "due";
    public const string Key = Prefix + "key";
    public const string Timestamp = Prefix + "timestamp";
    public const string RoutingKey = Prefix + "routing-key";
    public const string Ttl = Prefix + "ttl";
    public const string Lane = Prefix + "lane";
    public const string Tombstone = Prefix + "tombstone";
    public const string Actor = Prefix + "actor";
    public const string ScheduledBy = Prefix + "scheduled-by";
    public const string ScheduledAt = Prefix + "scheduled-at";
    public const string Position = Prefix + "position";
    public const string Failure = Prefix + "failure";
    public const string ReleasedFrom = Prefix + "released-from";

    public const byte FormatVersion = 1;
    public const byte IntentSuffix = 1;
    public const int MarkerSize = 24;

    public static string Code(TargetKind kind) => kind switch
    {
        TargetKind.Topic => "TOPIC",
        TargetKind.Queue => "QUEUE",
        TargetKind.Exchange => "EXCHANGE",
        _ => throw new ArgumentOutOfRangeException(nameof(kind), kind, null),
    };

    public static TargetKind ParseKind(string code) => code switch
    {
        "TOPIC" => TargetKind.Topic,
        "QUEUE" => TargetKind.Queue,
        "EXCHANGE" => TargetKind.Exchange,
        _ => throw new LogCorruptionException($"'{code}' is not a schedule target kind."),
    };

    // ---- Keys ----

    public static byte[] ScheduleKey(Guid id) => GuidBytes(id);

    public static byte[] IntentKey(Guid id)
    {
        var key = new byte[17];
        id.TryWriteBytes(key, bigEndian: true, out _);
        key[16] = IntentSuffix;
        return key;
    }

    // ---- Schedule ----

    public static AppendRecord Schedule(ScheduledEnvelope e)
    {
        var headers = new List<RecordHeader>(e.Headers.Count + 12);
        headers.AddRange(e.Headers);
        headers.Add(new RecordHeader(Version, [FormatVersion]));
        headers.Add(new RecordHeader(Record, [(byte)DelayRecordType.Schedule]));
        headers.Add(new RecordHeader(TargetKindHeader, Encoding.UTF8.GetBytes(Code(e.Kind))));
        headers.Add(new RecordHeader(Target, GuidBytes(e.TargetId)));
        headers.Add(new RecordHeader(Due, Int64Bytes(e.DueMs)));
        if (e.Key is not null)
            headers.Add(new RecordHeader(Key, e.Key));
        if (e.Timestamp is { } timestamp)
            headers.Add(new RecordHeader(Timestamp, Int64Bytes(timestamp)));
        if (e.RoutingKey is not null)
            headers.Add(new RecordHeader(RoutingKey, Encoding.UTF8.GetBytes(e.RoutingKey)));
        if (e.TtlMs is { } ttl)
            headers.Add(new RecordHeader(Ttl, Int64Bytes(ttl)));
        if (e.Lane is { } lane)
            headers.Add(new RecordHeader(Lane, [(byte)lane]));
        if (e.Value is null)
            headers.Add(new RecordHeader(Tombstone, []));
        headers.Add(new RecordHeader(Actor, Encoding.UTF8.GetBytes(e.Actor)));
        return new AppendRecord(ScheduleKey(e.Id), e.Value ?? [], null, headers);
    }

    // ---- Intent ----

    public static AppendRecord Intent(ReleaseIntent intent)
    {
        var value = new byte[1 + 16 + 4 + (intent.Ends.Count * 24)];
        value[0] = FormatVersion;
        intent.TargetTopicId.TryWriteBytes(value.AsSpan(1, 16), bigEndian: true, out _);
        BinaryPrimitives.WriteInt32BigEndian(value.AsSpan(17), intent.Ends.Count);
        var at = 21;
        foreach (var end in intent.Ends)
        {
            end.PartitionId.TryWriteBytes(value.AsSpan(at, 16), bigEndian: true, out _);
            BinaryPrimitives.WriteInt64BigEndian(value.AsSpan(at + 16), end.EndOffset);
            at += 24;
        }

        return new AppendRecord(IntentKey(intent.ScheduleId), value, null, TypeHeaders(DelayRecordType.Intent));
    }

    public static AppendRecord IntentDone(Guid id) => new(IntentKey(id), null, null, TypeHeaders(DelayRecordType.Intent));

    // ---- Outcomes ----

    public static AppendRecord Outcome(DelayOutcome o)
    {
        var headers = new List<RecordHeader>(TypeHeaders(o.Type))
        {
            new(TargetKindHeader, Encoding.UTF8.GetBytes(Code(o.Kind))),
            new(Target, GuidBytes(o.TargetId)),
            new(Due, Int64Bytes(o.DueMs)),
            new(Actor, Encoding.UTF8.GetBytes(o.Actor)),
            new(ScheduledBy, Encoding.UTF8.GetBytes(o.ScheduledBy)),
            new(ScheduledAt, Int64Bytes(o.ScheduledAtMs)),
            new(Position, Marker(o.DelayPartitionId, o.DelayOffset)),
        };
        if (o.Failure is not null)
            headers.Add(new RecordHeader(Failure, Encoding.UTF8.GetBytes(o.Failure)));
        return new AppendRecord(ScheduleKey(o.Id), null, o.AtMs, headers);
    }

    // ---- Decoding ----

    /// <summary>The type of a delay-log record and its schedule id.</summary>
    public static (DelayRecordType Type, Guid Id) Classify(LogRecord record)
    {
        if (record.Key is not { Length: 16 or 17 } key)
            throw new LogCorruptionException($"Delay-log record {record.Offset} has a key of {record.Key?.Length ?? -1} bytes.");
        var block = ReservedBlock(record);
        if (block[Version] is not [FormatVersion] || block.GetValueOrDefault(Record) is not [var type] || type is < 1 or > 4)
            throw new LogCorruptionException($"Delay-log record {record.Offset} has an unknown version or record type.");
        return ((DelayRecordType)type, new Guid(key.AsSpan(0, 16), bigEndian: true));
    }

    public static ScheduledEnvelope DecodeSchedule(LogRecord record)
    {
        var (_, id) = Classify(record);
        var start = BlockStart(record);
        var block = ReservedBlock(record);
        var envelope = new ScheduledEnvelope(
            id,
            ParseKind(Text(block, TargetKindHeader, record.Offset)),
            new Guid(Fixed(block, Target, 16, record.Offset), bigEndian: true),
            BinaryPrimitives.ReadInt64BigEndian(Fixed(block, Due, 8, record.Offset)),
            block.GetValueOrDefault(Key),
            block.ContainsKey(Tombstone) ? null : record.Value,
            [.. record.Headers.Take(start)],
            block.ContainsKey(Timestamp) ? BinaryPrimitives.ReadInt64BigEndian(Fixed(block, Timestamp, 8, record.Offset)) : null,
            block.TryGetValue(RoutingKey, out var routing) && routing is not null ? Encoding.UTF8.GetString(routing) : null,
            block.ContainsKey(Ttl) ? BinaryPrimitives.ReadInt64BigEndian(Fixed(block, Ttl, 8, record.Offset)) : null,
            block.TryGetValue(Lane, out var lane) && lane is [var l] && l <= (byte)PriorityLane.Low ? (PriorityLane)l : null,
            Text(block, Actor, record.Offset))
        {
            ScheduledAtMs = record.Timestamp,
        };
        return envelope;
    }

    public static ReleaseIntent DecodeIntent(LogRecord record)
    {
        var (_, id) = Classify(record);
        var value = record.Value ?? throw new LogCorruptionException($"Delay-log intent {record.Offset} has no value.");
        if (value.Length < 21 || value[0] != FormatVersion)
            throw new LogCorruptionException($"Delay-log intent {record.Offset} is malformed.");
        var count = BinaryPrimitives.ReadInt32BigEndian(value.AsSpan(17));
        if (count < 0 || value.Length != 21 + ((long)count * 24))
            throw new LogCorruptionException($"Delay-log intent {record.Offset} has a bad partition count.");
        var ends = new List<PartitionEnd>(count);
        for (var i = 0; i < count; i++)
        {
            var at = 21 + (i * 24);
            ends.Add(new PartitionEnd(new Guid(value.AsSpan(at, 16), bigEndian: true), BinaryPrimitives.ReadInt64BigEndian(value.AsSpan(at + 16))));
        }

        return new ReleaseIntent(id, new Guid(value.AsSpan(1, 16), bigEndian: true), ends);
    }

    public static DelayOutcome DecodeOutcome(LogRecord record)
    {
        var (type, id) = Classify(record);
        var block = ReservedBlock(record);
        var position = Fixed(block, Position, MarkerSize, record.Offset);
        var (partitionId, offset) = ParseMarker(position);
        return new DelayOutcome(
            id, type, Text(block, Actor, record.Offset), record.Timestamp,
            block.TryGetValue(Failure, out var failure) && failure is not null ? Encoding.UTF8.GetString(failure) : null,
            ParseKind(Text(block, TargetKindHeader, record.Offset)),
            new Guid(Fixed(block, Target, 16, record.Offset), bigEndian: true),
            BinaryPrimitives.ReadInt64BigEndian(Fixed(block, Due, 8, record.Offset)),
            Text(block, ScheduledBy, record.Offset),
            BinaryPrimitives.ReadInt64BigEndian(Fixed(block, ScheduledAt, 8, record.Offset)),
            partitionId, offset);
    }

    // ---- The release marker ----

    public static byte[] Marker(Guid delayPartitionId, long offset)
    {
        var bytes = new byte[MarkerSize];
        delayPartitionId.TryWriteBytes(bytes, bigEndian: true, out _);
        BinaryPrimitives.WriteInt64BigEndian(bytes.AsSpan(16), offset);
        return bytes;
    }

    public static (Guid PartitionId, long Offset) ParseMarker(ReadOnlySpan<byte> marker) =>
        (new Guid(marker[..16], bigEndian: true), BinaryPrimitives.ReadInt64BigEndian(marker[16..]));

    /// <summary>The <c>__delay.released-from</c> marker of a record (the last one), or null.</summary>
    public static (Guid PartitionId, long Offset)? ReleasedFromOf(IReadOnlyList<RecordHeader> headers)
    {
        for (var i = headers.Count - 1; i >= 0; i--)
        {
            if (headers[i].Key == ReleasedFrom && headers[i].Value is { Length: MarkerSize } bytes)
                return ParseMarker(bytes);
        }

        return null;
    }

    // ---- Helpers ----

    private static List<RecordHeader> TypeHeaders(DelayRecordType type) =>
        [new RecordHeader(Version, [FormatVersion]), new RecordHeader(Record, [(byte)type])];

    private static int BlockStart(LogRecord record)
    {
        for (var i = record.Headers.Count - 1; i >= 0; i--)
        {
            if (record.Headers[i].Key == Version)
                return i;
        }

        throw new LogCorruptionException($"Delay-log record {record.Offset} has no {Version} header.");
    }

    private static Dictionary<string, byte[]?> ReservedBlock(LogRecord record)
    {
        var block = new Dictionary<string, byte[]?>(StringComparer.Ordinal);
        for (var i = BlockStart(record); i < record.Headers.Count; i++)
            block[record.Headers[i].Key] = record.Headers[i].Value;
        return block;
    }

    private static byte[] Fixed(Dictionary<string, byte[]?> block, string name, int size, long offset) =>
        block.TryGetValue(name, out var value) && value is not null && value.Length == size
            ? value
            : throw new LogCorruptionException($"Delay-log record {offset} has no {size}-byte {name} header.");

    private static string Text(Dictionary<string, byte[]?> block, string name, long offset) =>
        block.TryGetValue(name, out var value) && value is not null
            ? Encoding.UTF8.GetString(value)
            : throw new LogCorruptionException($"Delay-log record {offset} has no {name} header.");

    private static byte[] GuidBytes(Guid value)
    {
        var bytes = new byte[16];
        value.TryWriteBytes(bytes, bigEndian: true, out _);
        return bytes;
    }

    private static byte[] Int64Bytes(long value)
    {
        var bytes = new byte[8];
        BinaryPrimitives.WriteInt64BigEndian(bytes, value);
        return bytes;
    }
}
