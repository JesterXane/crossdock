using System.Text;
using Crossdock.Messaging.Scheduling;
using Crossdock.Messaging.Storage;

namespace Crossdock.Messaging.RequestReply;

/// <summary>What a reply says: a reply from a responder, or the broker's error reply for a request that was dead-lettered.</summary>
internal enum ReplyStatus : byte
{
    /// <summary>The value is the responder's reply, encoded by the wire codec.</summary>
    Ok = 0,

    /// <summary>The responders gave up on the request (MSG 5): the value is the reason, in UTF-8.</summary>
    DeadLettered = 1,
}

/// <summary>The MSG 8 headers of a request, as read from a record.</summary>
internal readonly record struct RequestStamp(Guid CorrelationId, Guid ReplyTo, long? ExpiresAtMs);

/// <summary>The MSG 8 headers of a reply, as read from a record.</summary>
internal readonly record struct ReplyStamp(Guid CorrelationId, ReplyStatus Status, string? RepliedBy);

/// <summary>
/// The reserved headers of MSG 8 (request/reply). Producers may not set any header starting with <c>__rpc.</c>: the
/// publish is refused with ReservedHeader (<see cref="ReservedHeaders.ProducerForbiddenPrefixes"/>).
/// <code>
/// header                  on                         encoding
/// __rpc.version           requests, replies          1 byte: 1
/// __rpc.correlation-id    requests, replies, and     16 bytes: the request's UUIDv7, RFC 9562 order (big-endian)
///                         the queue pointers of
///                         requests
/// __rpc.reply-to          requests                   16 bytes: the requester's inbox incarnation id (big-endian)
/// __rpc.replied-by        replies                    UTF-8: the actor of the responder (system for the broker)
/// __rpc.status            replies                    1 byte: 0 a reply, 1 the request was dead-lettered
/// </code>
/// A request's deadline is its <c>__ttl.expires-at</c> (MSG 7), stamped by the broker at the request's timeout.
/// </summary>
internal static class RpcHeaders
{
    public const string Prefix = "__rpc.";
    public const string Version = "__rpc.version";
    public const string CorrelationId = "__rpc.correlation-id";
    public const string ReplyTo = "__rpc.reply-to";
    public const string RepliedBy = "__rpc.replied-by";
    public const string Status = "__rpc.status";

    /// <summary>The only version of these headers so far.</summary>
    public const byte CurrentVersion = 1;

    public static byte[] EncodeGuid(Guid value)
    {
        var bytes = new byte[16];
        value.TryWriteBytes(bytes, bigEndian: true, out _);
        return bytes;
    }

    /// <summary>The headers the broker adds to a request.</summary>
    public static RecordHeader[] ForRequest(Guid correlationId, Guid replyTo) =>
    [
        new(Version, [CurrentVersion]),
        new(CorrelationId, EncodeGuid(correlationId)),
        new(ReplyTo, EncodeGuid(replyTo)),
    ];

    /// <summary>The headers of a reply.</summary>
    public static RecordHeader[] ForReply(Guid correlationId, ReplyStatus status, string repliedBy) =>
    [
        new(Version, [CurrentVersion]),
        new(CorrelationId, EncodeGuid(correlationId)),
        new(RepliedBy, Encoding.UTF8.GetBytes(repliedBy)),
        new(Status, [(byte)status]),
    ];

    /// <summary>The correlation id of a record (a request, a reply or a request's queue pointer); null when it has none.</summary>
    public static Guid? CorrelationOf(IReadOnlyList<RecordHeader>? headers) => GuidOf(headers, CorrelationId);

    /// <summary>The request stamp of a record; null when it is not a request of a version this code reads.</summary>
    public static RequestStamp? RequestOf(IReadOnlyList<RecordHeader>? headers)
    {
        if (headers is null || !IsCurrentVersion(headers) || GuidOf(headers, CorrelationId) is not { } id || GuidOf(headers, ReplyTo) is not { } replyTo)
            return null;
        return new RequestStamp(id, replyTo, ReservedHeaders.ExpiryOf(headers));
    }

    /// <summary>The reply stamp of a record; null when it is not a reply of a version this code reads.</summary>
    public static ReplyStamp? ReplyOf(IReadOnlyList<RecordHeader>? headers)
    {
        if (headers is null || !IsCurrentVersion(headers) || GuidOf(headers, CorrelationId) is not { } id || Last(headers, Status) is not [var status] || status > 1)
            return null;
        var repliedBy = Last(headers, RepliedBy) is { } actor ? Encoding.UTF8.GetString(actor) : null;
        return new ReplyStamp(id, (ReplyStatus)status, repliedBy);
    }

    private static bool IsCurrentVersion(IReadOnlyList<RecordHeader> headers) => Last(headers, Version) is [CurrentVersion];

    private static Guid? GuidOf(IReadOnlyList<RecordHeader>? headers, string name) =>
        headers is not null && Last(headers, name) is { Length: 16 } bytes ? new Guid(bytes, bigEndian: true) : null;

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
