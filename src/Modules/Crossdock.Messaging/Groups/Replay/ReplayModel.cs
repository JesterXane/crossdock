namespace Crossdock.Messaging.Groups.Replay;

/// <summary>
/// Rewinds a group in one topic or queue it reads (MSG 6): to given offsets in given partitions, or every partition to its
/// earliest offset, its latest, or a time. Cooperative: only the rewound partitions pause. Audited, with the actor of the
/// caller's scope.
/// </summary>
internal sealed record RewindGroup(string Group, SubscriptionTarget Target, RewindTo To) : IGroupCommand;

/// <summary>A rewind that happened: its audit action and what it did.</summary>
internal sealed record GroupRewound(Guid ActionId, Guid GroupId, Guid TopicId, RewindOutcome Outcome);

internal enum ReplayErrorCode
{
    /// <summary>No group has that name.</summary>
    GroupNotFound,

    /// <summary>No topic a group can read has that name.</summary>
    TopicNotFound,

    /// <summary>No queue has that name.</summary>
    QueueNotFound,

    /// <summary>The group does not read that topic or queue.</summary>
    NotSubscribed,

    /// <summary>An offsets rewind names no partition.</summary>
    NoPartitions,

    /// <summary>A partition is named more than once.</summary>
    DuplicatePartition,

    /// <summary>A named partition is not a partition of the topic (or not one the group reads).</summary>
    PartitionNotFound,

    /// <summary>A named partition has no data left.</summary>
    PartitionHasNoData,

    /// <summary>An offset is below the partition's log start or above its end.</summary>
    OffsetOutOfRange,

    /// <summary>A dead letter of an affected partition is not written yet; try again in a moment.</summary>
    DeadLetterPending,
}

/// <summary>An expected failure of a replay command. Nothing was changed when it is returned.</summary>
internal sealed record ReplayError(ReplayErrorCode Code, string Message);
