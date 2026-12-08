using Crossdock.Messaging.Groups.Priority;
using Crossdock.Messaging.Storage;

namespace Crossdock.Messaging.Scheduling;

/// <summary>What a scheduled message is published to when it is due: a topic, a queue, or an exchange with a routing key.</summary>
internal abstract record ScheduleTarget
{
    /// <summary>A plain topic, by name.</summary>
    public sealed record Topic(string Name) : ScheduleTarget;

    /// <summary>A queue (MSG 3), by name: released through the default exchange with the queue's name as routing key.</summary>
    public sealed record Queue(string Name) : ScheduleTarget;

    /// <summary>An exchange, by name, with the routing key: routed with the bindings that exist when the message is due.</summary>
    public sealed record Exchange(string Name, string RoutingKey) : ScheduleTarget;
}

/// <summary>When a scheduled message is due.</summary>
internal abstract record DeliveryTime
{
    /// <summary>After a delay from now (the broker's clock). Zero or less is due at once.</summary>
    public sealed record After(TimeSpan Delay) : DeliveryTime;

    /// <summary>At a time. A time in the past is due at once (it still gets a schedule id).</summary>
    public sealed record At(DateTimeOffset Time) : DeliveryTime;
}

/// <summary>
/// Schedules a message: it waits in the delay log and is published to <paramref name="Target"/> when it is due, once.
/// <paramref name="Ttl"/> is its time to live, counted from its release; <paramref name="Lane"/> its priority lane (refused
/// for a topic; ignored by a queue without lanes).
/// </summary>
internal sealed record ScheduleMessage(ScheduleTarget Target, AppendRecord Message, DeliveryTime When, TimeSpan? Ttl = null, PriorityLane? Lane = null);

/// <summary>A scheduled message: its schedule id (UUIDv7) and when it is due.</summary>
internal sealed record Scheduled(Guid ScheduleId, DateTimeOffset DueAt);

/// <summary>Cancels a scheduled message that is still waiting: it is never delivered.</summary>
internal sealed record CancelScheduled(Guid ScheduleId);

/// <summary>Lists the messages still waiting, earliest due first, up to <paramref name="Limit"/>.</summary>
internal sealed record ListScheduled(int Limit = 1000);

/// <summary>Inspects a scheduled message: waiting, released or cancelled.</summary>
internal sealed record InspectScheduled(Guid ScheduleId);

/// <summary>Where a scheduled message stands.</summary>
internal enum ScheduleState
{
    /// <summary>Waiting in the delay log.</summary>
    Pending,

    /// <summary>Released: published to its target (or its publish failed: see <see cref="ScheduleInfo.ReleaseFailure"/>).</summary>
    Released,

    /// <summary>Cancelled before it was due: never delivered.</summary>
    Cancelled,
}

/// <summary>
/// A scheduled message as list and inspect show it. <see cref="Key"/>, <see cref="Ttl"/> and <see cref="Lane"/> are known
/// while it waits (from the delay log); after it ends they come from the audit, which does not keep them (null).
/// </summary>
internal sealed record ScheduleInfo(
    Guid ScheduleId,
    ScheduleState State,
    TargetKind TargetKind,
    Guid TargetId,
    DateTimeOffset DueAt,
    DateTimeOffset ScheduledAt,
    string ScheduledBy,
    byte[]? Key,
    TimeSpan? Ttl,
    PriorityLane? Lane,
    string? EndedBy,
    DateTimeOffset? EndedAt,
    string? ReleaseFailure);

internal enum SchedulingErrorCode
{
    /// <summary>The topic, queue or exchange does not exist.</summary>
    TargetNotFound,

    /// <summary>The message has no value, or a target name or routing key is not valid.</summary>
    InvalidMessage,

    /// <summary>The time to live is not a positive whole number of milliseconds.</summary>
    InvalidTtl,

    /// <summary>A lane was given for a topic target: lanes belong to queues.</summary>
    LaneNotAllowed,

    /// <summary>A header uses a prefix only the broker may set (<c>__ttl.</c>, <c>__lane</c>, <c>__delay.</c>; MSG 8: <c>__rpc.</c>; MSG 9: <c>__event.</c>).</summary>
    ReservedHeader,

    /// <summary>The message does not fit a segment of the delay log.</summary>
    RecordTooLarge,

    /// <summary>The message was already released: too late to cancel.</summary>
    AlreadyReleased,

    /// <summary>The message was already cancelled.</summary>
    AlreadyCancelled,

    /// <summary>No message was ever scheduled with this id.</summary>
    Unknown,

    /// <summary>The list limit is not positive.</summary>
    InvalidLimit,
}

/// <summary>An expected failure of a scheduling command.</summary>
internal sealed record SchedulingError(SchedulingErrorCode Code, string Message);
