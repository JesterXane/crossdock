namespace Crossdock.Messaging.Data.Entities;

/// <summary>
/// MSG 8: a requester instance's reply inbox. The inbox is the hidden topic <see cref="TopicId"/> (named
/// <c>__rpc.inbox.&lt;Id&gt;</c>); <see cref="Id"/> is its incarnation id, carried by every request it sends as
/// <c>__rpc.reply-to</c>. One inbox per instance id. Heartbeats are in memory; the row is deleted with the topic when the
/// inbox expires.
/// </summary>
internal sealed class ReplyInboxRow
{
    public Guid Id { get; set; }

    public Guid TopicId { get; set; }

    /// <summary>The requester instance's id (a logical name until separate app instances exist, MSG 12 and 19).</summary>
    public string InstanceId { get; set; } = "";

    public DateTime CreatedAt { get; set; }
}

/// <summary>How a request ended without a reply (reference data): TIMED_OUT or CANCELLED.</summary>
internal sealed class RequestEndCode
{
    public string Code { get; set; } = "";
    public string Name { get; set; } = "";
}

/// <summary>What a request was published to (reference data): TOPIC, QUEUE or EXCHANGE.</summary>
internal sealed class RequestTargetKind
{
    public string Code { get; set; } = "";
    public string Name { get; set; } = "";
}

/// <summary>
/// A request that ended without a reply: it timed out or was cancelled (at most one row per request). Who (the canceller, or
/// "system" for a timeout) and when, the requester's inbox, the target and the timeout. Successful round trips are not
/// stored (they are counted in memory). The inbox and the target are not foreign keys: the audit outlives them.
/// </summary>
internal sealed class RequestEnd
{
    /// <summary>The request's correlation id (UUIDv7).</summary>
    public Guid CorrelationId { get; set; }

    public string EndCode { get; set; } = "";

    public string Actor { get; set; } = "";

    public DateTime At { get; set; }

    public Guid InboxId { get; set; }

    public string TargetKindCode { get; set; } = "";

    /// <summary>messaging_topics.Id, messaging_queues.Id or messaging_exchanges.Id, by <see cref="TargetKindCode"/>.</summary>
    public Guid TargetId { get; set; }

    public long TimeoutMs { get; set; }
}

/// <summary>Why a reply was not delivered (reference data): TIMED_OUT, CANCELLED, DUPLICATE, UNMATCHED or INBOX_EXPIRED.</summary>
internal sealed class LateReplyReason
{
    public string Code { get; set; } = "";
    public string Name { get; set; } = "";
}

/// <summary>
/// A reply that did not reach a caller: it came after its caller timed out or cancelled, it was a second reply to the same
/// request, nobody waited for it, or its inbox expired before it was read. <see cref="Actor"/> is who recorded it (the broker,
/// "system"). A reply that was stored in its inbox has a <see cref="LateReplyPosition"/> (where it sat) and, when it carried
/// <c>__rpc.replied-by</c>, a <see cref="LateReplyResponder"/>; a reply refused because its inbox was gone (never stored) has
/// an <see cref="UnstoredLateReply"/> instead, which holds its responder.
/// </summary>
internal sealed class LateReply
{
    public Guid Id { get; set; }

    public Guid CorrelationId { get; set; }

    public string ReasonCode { get; set; } = "";

    public string Actor { get; set; } = "";

    public DateTime At { get; set; }

    /// <summary>The inbox the reply was addressed to (its __rpc.reply-to); not a foreign key: the inbox may be gone.</summary>
    public Guid InboxId { get; set; }
}

/// <summary>
/// Subtype of a stored late reply (one with a <see cref="LateReplyPosition"/>) that carried <c>__rpc.replied-by</c>: the
/// responder's actor ("system" for the broker's dead-letter reply). An unstored late reply's responder is in
/// <see cref="UnstoredLateReply"/>, never here, so each fact is stored once.
/// </summary>
internal sealed class LateReplyResponder
{
    public Guid LateReplyId { get; set; }

    public string RepliedBy { get; set; } = "";
}

/// <summary>
/// Subtype of a late reply that was stored in its inbox: its position there (one row per stored reply, so recording it twice,
/// after a crash, adds nothing). A reply whose inbox was already gone was never stored and has no row.
/// </summary>
internal sealed class LateReplyPosition
{
    public Guid LateReplyId { get; set; }

    public Guid InboxPartitionId { get; set; }

    public long InboxOffset { get; set; }
}

/// <summary>
/// Subtype of a late reply that was never stored (its inbox was gone, INBOX_EXPIRED): its natural key, the request's
/// correlation id, the reason and the responder, unique together, so recording the same refused reply twice adds nothing
/// (rule 4). <see cref="CorrelationId"/> and <see cref="ReasonCode"/> are copies of the <see cref="LateReply"/> row's, kept so
/// one unique index covers the key; <see cref="Data.MessagingDbContext"/> refuses a save where they differ.
/// </summary>
internal sealed class UnstoredLateReply
{
    public Guid LateReplyId { get; set; }

    /// <summary>A copy of messaging_late_replies.CorrelationId of the same row.</summary>
    public Guid CorrelationId { get; set; }

    /// <summary>A copy of messaging_late_replies.ReasonCode of the same row.</summary>
    public string ReasonCode { get; set; } = "";

    /// <summary>The responder's actor (<c>__rpc.replied-by</c>).</summary>
    public string RepliedBy { get; set; } = "";
}

/// <summary>
/// A cancelled request a consumer group skipped instead of delivering (MSG 8): acked unseen, at its position in the group's
/// partition (one row per group and position). The group and partition are not foreign keys: the audit outlives them.
/// </summary>
internal sealed class CancelledRequestSkip
{
    public Guid Id { get; set; }

    public Guid CorrelationId { get; set; }

    public Guid GroupId { get; set; }

    public Guid PartitionId { get; set; }

    public long Offset { get; set; }

    public string Actor { get; set; } = "";

    public DateTime At { get; set; }
}

/// <summary>The reference codes of MSG 8, as seeded by the migration.</summary>
internal static class RequestCodes
{
    public const string TimedOut = "TIMED_OUT";
    public const string Cancelled = "CANCELLED";
    public const string Duplicate = "DUPLICATE";
    public const string Unmatched = "UNMATCHED";
    public const string InboxExpired = "INBOX_EXPIRED";

    public const string Topic = "TOPIC";
    public const string Queue = "QUEUE";
    public const string Exchange = "EXCHANGE";
}
