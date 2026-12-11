using System.Buffers.Binary;
using System.Text;
using Crossdock.Wire.Events;
using Crossdock.Wire.Requests;
using Crossdock.Messaging.Storage;

namespace Crossdock.Messaging.Events;

/// <summary>The MSG 9 headers of an event, as read from a record.</summary>
internal sealed record EventStamp(Guid MessageId, Guid AggregateId, long Sequence, DateTimeOffset OccurredAt, Guid CorrelationId, string Source);

/// <summary>
/// The reserved headers of MSG 9 (events from an outbox). Producers may not set any header starting with <c>__event.</c>:
/// the publish is refused with ReservedHeader (<see cref="Scheduling.ReservedHeaders.ProducerForbiddenPrefixes"/>).
/// <code>
/// header                  encoding
/// __event.version         1 byte: 1
/// __event.message-id      16 bytes: the outbox row id (UUIDv7), RFC 9562 order (big-endian)
/// __event.aggregate-id    16 bytes, big-endian (also the record key)
/// __event.sequence        8 bytes: the event's position in its aggregate, big-endian
/// __event.occurred-at     8 bytes: Unix milliseconds, big-endian
/// __event.correlation-id  16 bytes, big-endian
/// __event.source          UTF-8: the producing module
/// </code>
/// </summary>
internal static class EventHeaders
{
    public const string Prefix = "__event.";
    public const string Version = "__event.version";
    public const string MessageId = "__event.message-id";
    public const string AggregateId = "__event.aggregate-id";
    public const string Sequence = "__event.sequence";
    public const string OccurredAt = "__event.occurred-at";
    public const string CorrelationId = "__event.correlation-id";
    public const string Source = "__event.source";

    /// <summary>The only version of these headers so far.</summary>
    public const byte CurrentVersion = 1;

    public static byte[] EncodeGuid(Guid value)
    {
        var bytes = new byte[16];
        value.TryWriteBytes(bytes, bigEndian: true, out _);
        return bytes;
    }

    public static RecordHeader[] For(OutgoingEvent @event)
    {
        var sequence = new byte[8];
        BinaryPrimitives.WriteInt64BigEndian(sequence, @event.AggregateSequence);
        var occurredAt = new byte[8];
        BinaryPrimitives.WriteInt64BigEndian(occurredAt, @event.OccurredAt.ToUnixTimeMilliseconds());
        return
        [
            new(Version, [CurrentVersion]),
            new(MessageId, EncodeGuid(@event.MessageId)),
            new(AggregateId, EncodeGuid(@event.AggregateId)),
            new(Sequence, sequence),
            new(OccurredAt, occurredAt),
            new(CorrelationId, EncodeGuid(@event.CorrelationId)),
            new(Source, Encoding.UTF8.GetBytes(@event.SourceModule)),
        ];
    }

    /// <summary>The event stamp of a record; null when it is not an event of a version this code reads.</summary>
    public static EventStamp? Of(IReadOnlyList<RecordHeader>? headers)
    {
        if (headers is null || Last(headers, Version) is not [CurrentVersion])
            return null;
        if (GuidOf(headers, MessageId) is not { } messageId || GuidOf(headers, AggregateId) is not { } aggregateId || GuidOf(headers, CorrelationId) is not { } correlationId)
            return null;
        if (Last(headers, Sequence) is not { Length: 8 } sequence || Last(headers, OccurredAt) is not { Length: 8 } occurredAt || Last(headers, Source) is not { } source)
            return null;
        string module;
        try
        {
            module = new UTF8Encoding(false, throwOnInvalidBytes: true).GetString(source);
        }
        catch (DecoderFallbackException)
        {
            return null;
        }

        var ms = BinaryPrimitives.ReadInt64BigEndian(occurredAt);
        if (ms < DateTimeOffset.MinValue.ToUnixTimeMilliseconds() || ms > DateTimeOffset.MaxValue.ToUnixTimeMilliseconds())
            return null;
        return new EventStamp(messageId, aggregateId, BinaryPrimitives.ReadInt64BigEndian(sequence), DateTimeOffset.FromUnixTimeMilliseconds(ms), correlationId, module);
    }

    private static Guid? GuidOf(IReadOnlyList<RecordHeader> headers, string name) =>
        Last(headers, name) is { Length: 16 } bytes ? new Guid(bytes, bigEndian: true) : null;

    private static byte[]? Last(IReadOnlyList<RecordHeader> headers, string name)
    {
        for (var i = headers.Count - 1; i >= 0; i--)
        {
            if (headers[i].Key == name)
                return headers[i].Value;
        }

        return null;
    }
}
