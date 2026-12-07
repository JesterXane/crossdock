namespace Crossdock.Messaging.Data.Entities;

// Dead letters (MSG 5). The dead letters themselves are records of hidden DLQ topics (files); retries, parked keys and redrive
// progress are records of __consumer_offsets. These tables map each subscription to its DLQ and audit every action on dead
// letters. Every action row has an actor; the broker writes "system".

/// <summary>
/// A group's dead-letter queue for one topic or queue it reads: the hidden topic that holds its dead letters. Created on the
/// first dead letter; kept when the group unsubscribes or the source topic is deleted, so the source is not a foreign key;
/// deleted with the group.
/// </summary>
internal sealed class DeadLetterQueue
{
    public Guid GroupId { get; set; }
    public Guid SourceTopicId { get; set; }
    public Guid DlqTopicId { get; set; }
}

/// <summary>An action on dead letters (reference data): DEAD_LETTERED, REDRIVEN, REDRIVE_COMPLETED, RELEASED, DISCARDED or SUPERSEDED.</summary>
internal sealed class DeadLetterActionCode
{
    public string Code { get; set; } = "";
    public string Name { get; set; } = "";
}

/// <summary>Why a message was dead-lettered (reference data): NACK or VISIBILITY_TIMEOUT.</summary>
internal sealed class DeadLetterReasonCode
{
    public string Code { get; set; } = "";
    public string Name { get; set; } = "";
}

/// <summary>
/// One action on a group's dead letters for one source topic: who did it and when. Its details are in the subtype table of
/// its action code. The source topic is not a foreign key: the audit outlives a deleted topic.
/// </summary>
internal sealed class DeadLetterAction
{
    public Guid Id { get; set; }
    public Guid GroupId { get; set; }
    public Guid TopicId { get; set; }
    public string ActionCode { get; set; } = "";

    /// <summary>Who did it: the text passed with the command, or "system" for the broker. JAM-81 turns it into a user.</summary>
    public string Actor { get; set; } = "";

    public DateTime At { get; set; }
}

/// <summary>Subtype of a DEAD_LETTERED action: the letter, where it came from, where it is, and why.</summary>
internal sealed class DeadLetterRecord
{
    public Guid ActionId { get; set; }

    /// <summary>The letter's <c>__dlq.id</c>.</summary>
    public Guid DeadLetterId { get; set; }

    public Guid SourcePartitionId { get; set; }
    public long SourceOffset { get; set; }
    public Guid DlqPartitionId { get; set; }
    public long DlqOffset { get; set; }
    public string ReasonCode { get; set; } = "";
    public int Attempts { get; set; }
    public DateTime DeadLetteredAt { get; set; }
}

/// <summary>Subtype of a dead letter: the reason a nack gave. No row when the nack gave none or the lease expired.</summary>
internal sealed class DeadLetterReasonDetail
{
    public Guid ActionId { get; set; }
    public string Detail { get; set; } = "";
}

/// <summary>Subtype of a dead letter: its record key. No row for a record without a key.</summary>
internal sealed class DeadLetterKey
{
    public Guid ActionId { get; set; }
    public byte[] Key { get; set; } = [];
}

/// <summary>Subtype of a dead letter that came from a redrive that failed again: that REDRIVEN action.</summary>
internal sealed class DeadLetterRedriveOrigin
{
    public Guid ActionId { get; set; }
    public Guid RedriveActionId { get; set; }
}

/// <summary>A key a REDRIVEN action's filter matched (any of them).</summary>
internal sealed class RedriveFilterKey
{
    public Guid RedriveActionId { get; set; }
    public byte[] Key { get; set; } = [];
}

/// <summary>The time range of a REDRIVEN action's filter: letters dead-lettered at or after From and before To.</summary>
internal sealed class RedriveFilterTimeRange
{
    public Guid RedriveActionId { get; set; }
    public DateTime FromUtc { get; set; }
    public DateTime ToUtc { get; set; }
}

/// <summary>The reason text of a REDRIVEN action's filter: a case-insensitive match on the reason code or detail.</summary>
internal sealed class RedriveFilterReason
{
    public Guid RedriveActionId { get; set; }
    public string Text { get; set; } = "";
}

/// <summary>A source partition a REDRIVEN action's filter matched (any of them).</summary>
internal sealed class RedriveFilterPartition
{
    public Guid RedriveActionId { get; set; }
    public Guid SourcePartitionId { get; set; }
}

/// <summary>A dead letter a REDRIVEN action's filter named (any of them).</summary>
internal sealed class RedriveFilterDeadLetter
{
    public Guid RedriveActionId { get; set; }
    public Guid DeadLetterActionId { get; set; }
}

/// <summary>A dead letter a REDRIVEN action sent back to its subscription.</summary>
internal sealed class RedriveItem
{
    public Guid RedriveActionId { get; set; }
    public Guid DeadLetterActionId { get; set; }
}

/// <summary>Subtype of a REDRIVE_COMPLETED action: the redriven letter a member acked, and the redrive it came from.</summary>
internal sealed class RedriveCompletion
{
    public Guid ActionId { get; set; }
    public Guid RedriveActionId { get; set; }
    public Guid DeadLetterActionId { get; set; }
}

/// <summary>Subtype of a RELEASED action: the dead letter whose key was released (the letter is skipped and stays open).</summary>
internal sealed class DeadLetterRelease
{
    public Guid ActionId { get; set; }
    public Guid DeadLetterActionId { get; set; }
}

/// <summary>Subtype of a DISCARDED action: the dead letter discarded.</summary>
internal sealed class DeadLetterDiscard
{
    public Guid ActionId { get; set; }
    public Guid DeadLetterActionId { get; set; }
}

/// <summary>The reference codes of dead-letter actions and reasons, as seeded by the migration.</summary>
internal static class DeadLetterCodes
{
    public const string DeadLettered = "DEAD_LETTERED";
    public const string Redriven = "REDRIVEN";
    public const string RedriveCompleted = "REDRIVE_COMPLETED";
    public const string Released = "RELEASED";
    public const string Discarded = "DISCARDED";

    /// <summary>MSG 6: a rewind delivers the letter's source message again, so the letter is resolved without being processed.</summary>
    public const string Superseded = "SUPERSEDED";

    public const string Nack = "NACK";
    public const string VisibilityTimeout = "VISIBILITY_TIMEOUT";

    /// <summary>MSG 7: its time to live ran out before a group delivered it.</summary>
    public const string Expired = "EXPIRED";
}
