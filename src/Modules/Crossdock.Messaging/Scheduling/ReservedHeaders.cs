using System.Buffers.Binary;
using Crossdock.Messaging.Groups.Priority;
using Crossdock.Messaging.Storage;

namespace Crossdock.Messaging.Scheduling;

/// <summary>
/// The reserved headers of MSG 7 that ride on messages, and the rule that producers may not set them.
/// <code>
/// header             on                                          encoding
/// __ttl.expires-at   topic records with a TTL; queue pointers    int64, big-endian, Unix ms: the absolute expiry, stamped
///                    with a TTL; exchange-log messages published  by the broker at append (append time + TTL)
///                    with a message TTL
/// __lane             queue pointers of a queue with lanes;       1 byte: 0 high, 2 low (absent: normal)
///                    exchange-log messages published with a lane
/// </code>
/// A producer's headers may not start with <c>__ttl.</c>, <c>__lane</c>, <c>__delay.</c> or (MSG 8) <c>__rpc.</c>: the
/// publish is refused with a ReservedHeader error, so no producer can forge an expiry, a lane, a release marker or a
/// request's correlation id and reply address (<see cref="RequestReply.RpcHeaders"/>).
/// </summary>
internal static class ReservedHeaders
{
    public const string ExpiresAt = "__ttl.expires-at";
    public const string Lane = "__lane";

    /// <summary>The header prefixes producers may not use.</summary>
    public static IReadOnlyList<string> ProducerForbiddenPrefixes { get; } = ["__ttl.", "__lane", DelayFormat.Prefix, RequestReply.RpcHeaders.Prefix, Events.EventHeaders.Prefix];

    /// <summary>The first header name a producer may not use, or null when every name is allowed.</summary>
    public static string? FirstForbidden(IReadOnlyList<RecordHeader>? headers)
    {
        if (headers is null)
            return null;
        foreach (var header in headers)
        {
            foreach (var prefix in ProducerForbiddenPrefixes)
            {
                if (header.Key.StartsWith(prefix, StringComparison.Ordinal))
                    return header.Key;
            }
        }

        return null;
    }

    /// <summary>The first forbidden header name among the records' headers, or null.</summary>
    public static string? FirstForbidden(IReadOnlyList<AppendRecord> records)
    {
        foreach (var record in records)
        {
            if (FirstForbidden(record.Headers) is { } name)
                return name;
        }

        return null;
    }

    public static string ForbiddenMessage(string name) =>
        $"Header '{name}' is reserved: headers starting with {string.Join(", ", ProducerForbiddenPrefixes.Select(p => $"'{p}'"))} are set by the broker only.";

    public static byte[] EncodeExpiry(long expiresAtMs)
    {
        var bytes = new byte[8];
        BinaryPrimitives.WriteInt64BigEndian(bytes, expiresAtMs);
        return bytes;
    }

    /// <summary>The <c>__ttl.expires-at</c> of the headers (the last one), or null when there is none.</summary>
    public static long? ExpiryOf(IReadOnlyList<RecordHeader> headers)
    {
        for (var i = headers.Count - 1; i >= 0; i--)
        {
            if (headers[i].Key == ExpiresAt && headers[i].Value is { Length: 8 } bytes)
                return BinaryPrimitives.ReadInt64BigEndian(bytes);
        }

        return null;
    }

    public static byte[] EncodeLane(PriorityLane lane) => [(byte)lane];

    /// <summary>The <c>__lane</c> of the headers, or <see cref="PriorityLane.Normal"/> when there is none.</summary>
    public static PriorityLane LaneOf(IReadOnlyList<RecordHeader> headers)
    {
        for (var i = headers.Count - 1; i >= 0; i--)
        {
            if (headers[i].Key == Lane && headers[i].Value is [var lane] && lane <= (byte)PriorityLane.Low)
                return (PriorityLane)lane;
        }

        return PriorityLane.Normal;
    }

    /// <summary><paramref name="headers"/> with <paramref name="added"/> after them (a new list).</summary>
    public static IReadOnlyList<RecordHeader> With(IReadOnlyList<RecordHeader>? headers, params ReadOnlySpan<RecordHeader> added)
    {
        var list = new List<RecordHeader>((headers?.Count ?? 0) + added.Length);
        if (headers is not null)
            list.AddRange(headers);
        foreach (var header in added)
            list.Add(header);
        return list;
    }
}

/// <summary>
/// How a publish stamps an expiry: <see cref="TtlMs"/> is the message's own TTL (the shorter of it and the topic's wins,
/// from the append time); <see cref="NotAfterMs"/> caps the expiry at an absolute time (a queue pointer's message expiry).
/// </summary>
internal readonly record struct ExpiryStamp(long? TtlMs, long? NotAfterMs = null)
{
    public static ExpiryStamp None => default;

    /// <summary>The absolute expiry for a record appended at <paramref name="nowMs"/> to a topic with <paramref name="topicTtlMs"/>; null when none applies.</summary>
    public long? ExpiresAt(long nowMs, long? topicTtlMs)
    {
        var fromTtl = TimeToLive.ExpiresAt(nowMs, TtlMs, topicTtlMs);
        return (fromTtl, NotAfterMs) switch
        {
            ({ } a, { } b) => Math.Min(a, b),
            ({ } a, null) => a,
            (null, { } b) => b,
            _ => null,
        };
    }
}
