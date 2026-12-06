using Crossdock.Messaging.Storage;

namespace Crossdock.Messaging.Groups;

/// <summary>
/// A message delivered to a group member. Ack, nack or extend it with the same object: <see cref="DeliveryId"/> names this
/// delivery, so a stale one (whose lease expired and which was delivered again) is refused. For a queue, <see cref="Message"/>
/// is the message its pointer points at, with its <see cref="RoutingKey"/>; <see cref="Offset"/> is the pointer's offset.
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
    DateTimeOffset LeaseExpiresAt);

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
}

/// <summary>An expected failure of a member operation. Nothing was changed when it is returned.</summary>
internal sealed record ConsumerError(ConsumerErrorCode Code, string Message);
