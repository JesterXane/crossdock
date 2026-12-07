namespace Crossdock.Messaging.Data.Entities;

/// <summary>
/// MSG 7: a topic's time to live (a plain topic's, or a queue's topic's). No row means the topic sets no TTL. A message
/// appended to it expires at the broker's append time plus the shorter of this and its own TTL.
/// </summary>
internal sealed class TopicTtl
{
    public Guid TopicId { get; set; }

    public long TtlMs { get; set; }
}

/// <summary>
/// MSG 7: the priority lanes of a queue (a subtype of queue): a row exists only for a queue declared with lanes, and holds
/// the weights of its three lanes. No row means the queue has no lanes. Lanes cannot be turned on or off after the queue is
/// declared; the weights can change.
/// </summary>
internal sealed class QueueLanes
{
    public Guid QueueId { get; set; }

    public int HighWeight { get; set; }

    public int NormalWeight { get; set; }

    public int LowWeight { get; set; }
}

/// <summary>An action on a scheduled message (reference data): SCHEDULED, RELEASED or CANCELLED.</summary>
internal sealed class ScheduleActionCode
{
    public string Code { get; set; } = "";
    public string Name { get; set; } = "";
}

/// <summary>What a scheduled message is published to when it is due (reference data): TOPIC, QUEUE or EXCHANGE.</summary>
internal sealed class ScheduleTargetKind
{
    public string Code { get; set; } = "";
    public string Name { get; set; } = "";
}

/// <summary>
/// One action on a scheduled message: who did it and when (the supertype). A message has at most one action of each code:
/// SCHEDULED, then either RELEASED or CANCELLED, so these rows are also the outcome of every schedule id. The delay log is
/// the commit point; these rows follow it (batched), and startup reconciles them with the log after a crash.
/// </summary>
internal sealed class ScheduleAction
{
    public Guid Id { get; set; }

    /// <summary>The schedule id (UUIDv7) the broker returned when the message was scheduled.</summary>
    public Guid ScheduleId { get; set; }

    public string ActionCode { get; set; } = "";

    /// <summary>Who did it: the text passed with the command, or "system" for the broker's releases.</summary>
    public string Actor { get; set; } = "";

    public DateTime At { get; set; }
}

/// <summary>
/// Subtype of a SCHEDULED action: what the message is published to, when it is due, and where it waits in the delay log.
/// The target is not a foreign key: the audit outlives a deleted topic, queue or exchange.
/// </summary>
internal sealed class ScheduledMessage
{
    public Guid ActionId { get; set; }

    public string TargetKindCode { get; set; } = "";

    /// <summary>messaging_topics.Id, messaging_queues.Id or messaging_exchanges.Id, by <see cref="TargetKindCode"/>.</summary>
    public Guid TargetId { get; set; }

    public DateTime DueAt { get; set; }

    public Guid DelayPartitionId { get; set; }

    public long DelayOffset { get; set; }
}

/// <summary>
/// Subtype of a RELEASED action whose publish failed at its due time (its target was deleted, or an exchange could not
/// route it): why. The message is not delivered and does not wait any longer. No row means it was published.
/// </summary>
internal sealed class ScheduleReleaseFailure
{
    public Guid ActionId { get; set; }

    public string Reason { get; set; } = "";
}

/// <summary>The reference codes of scheduled-message actions and targets, as seeded by the migration.</summary>
internal static class ScheduleCodes
{
    public const string Scheduled = "SCHEDULED";
    public const string Released = "RELEASED";
    public const string Cancelled = "CANCELLED";

    public const string Topic = "TOPIC";
    public const string Queue = "QUEUE";
    public const string Exchange = "EXCHANGE";
}
