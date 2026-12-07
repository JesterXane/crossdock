using Crossdock.Messaging.Groups.Offsets;
using Crossdock.Messaging.Storage;

namespace Crossdock.Messaging.Groups;

/// <summary>
/// A message delivered to a group member. Ack, nack or extend it with the same object: <see cref="DeliveryId"/> names this
/// delivery, so a stale one (whose lease expired and which was delivered again) is refused. For a queue, <see cref="Message"/>
/// is the message its pointer points at, with its <see cref="RoutingKey"/>; <see cref="Offset"/> is the pointer's offset. A
/// redriven dead letter (MSG 5) comes from the group's dead-letter queue: <see cref="PartitionId"/> and <see cref="Offset"/>
/// are its DLQ position, <see cref="Message"/> is the original record, and <see cref="Redrive"/> says where it came from.
/// </summary>
internal sealed record GroupDelivery(
    long DeliveryId,
    string Topic,
    string? Queue,
    Guid PartitionId,
    long Offset,
    int Attempt,
    LogRecord Message,
    string? RoutingKey,
    DateTimeOffset LeaseExpiresAt)
{
    public RedriveDelivery? Redrive { get; init; }

    /// <summary>
    /// True when the delivery is to a shadow group (MSG 6): the handler must not change production data (its own database
    /// writes are its duty), and the broker accepts its results and publishes only to its result sink.
    /// </summary>
    public bool IsShadow { get; init; }
}

/// <summary>
/// A parked key of a partition. <see cref="Origin"/> is null for an own park: the message at <see cref="Offset"/> was given up
/// on, and its letter is <see cref="DeadLetterId"/> (<see cref="State"/> says whether it is in the DLQ yet). Otherwise the
/// park was carried over a split or merge from the partition <see cref="Origin"/>. <see cref="HeldInPartition"/> is how many
/// held messages the partition has skipped so far, for all its parked keys. A pending keyless record has a null key.
/// </summary>
internal sealed record ParkedKey(
    Guid PartitionId, byte[]? Key, Guid? Origin, long Offset, ParkState State, Guid DeadLetterId, StoredCause? Cause, int HeldInPartition);

/// <summary>A redriven delivery: the dead letter it is, where it came from, and the redrive that sent it back.</summary>
internal sealed record RedriveDelivery(Guid SourceTopicId, Guid DeadLetterId, Guid SourcePartitionId, long SourceOffset, Guid RedriveActionId);

/// <summary>What a member owns right now, and what is moving to it or away from it.</summary>
internal sealed record MemberAssignment(IReadOnlyList<Guid> Owned, IReadOnlyList<Guid> Revoking, IReadOnlyList<Guid> Incoming);

/// <summary>One partition move of a cooperative rebalance, from the moment it was revoked to the moment the new owner got it.</summary>
internal sealed record PartitionHandoff(Guid PartitionId, string? From, string To, long RevokedAtMs, long HandedOverAtMs)
{
    public long PauseMs => HandedOverAtMs - RevokedAtMs;
}

internal enum ConsumerErrorCode
{
    /// <summary>No group has that name.</summary>
    GroupNotFound,

    /// <summary>The instance id is not a valid name.</summary>
    InvalidInstanceId,

    /// <summary>The member left, was declared dead, or was replaced by a member with its instance id.</summary>
    MemberGone,

    /// <summary>The delivery is not leased to this member any more: its lease expired, or it was acked or nacked already.</summary>
    LeaseExpired,

    /// <summary>A delay or lease extension is negative.</summary>
    InvalidDuration,

    /// <summary>A shadow member tried to publish outside its result sink, or to send a command that touches its live group (MSG 6).</summary>
    ShadowRefused,

    /// <summary>A result's headers use the reserved <c>__result.</c> prefix (MSG 6).</summary>
    ReservedHeader,

    /// <summary>A publish failed: no such topic, an internal topic, or the topic refused the records.</summary>
    PublishFailed,
}

/// <summary>An expected failure of a member operation. Nothing was changed when it is returned.</summary>
internal sealed record ConsumerError(ConsumerErrorCode Code, string Message);
