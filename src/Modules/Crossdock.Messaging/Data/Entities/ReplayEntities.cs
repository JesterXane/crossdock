namespace Crossdock.Messaging.Data.Entities;

// Replay and shadows (MSG 6). Positions, rewinds in progress and promotions in progress are records of __consumer_offsets;
// result sinks map a group to its hidden result topic; the shadow link ties a shadow group to its live group; and every
// rewind, start position, shadow creation, removal, comparison and promotion is audited, with an actor ("system" for the
// broker). The audit's group and topic ids are not foreign keys: the audit outlives a deleted topic and a live group
// retired by a promotion.

/// <summary>A group action (reference data): REWOUND, START_POSITION, SHADOW_CREATED, SHADOW_REMOVED, SHADOW_COMPARED or PROMOTED.</summary>
internal sealed class GroupActionCode
{
    public string Code { get; set; } = "";
    public string Name { get; set; } = "";
}

/// <summary>Where a rewind or a start position goes (reference data): OFFSETS, EARLIEST, LATEST or TIME.</summary>
internal sealed class PositionCode
{
    public string Code { get; set; } = "";
    public string Name { get; set; } = "";
}

/// <summary>
/// One action on a group: who did it and when. Its details are in the subtype table of its action code. A shadow's creation,
/// removal and comparison are filed under the live group; a promotion under the promoted (surviving) group.
/// </summary>
internal sealed class GroupAction
{
    public Guid Id { get; set; }
    public Guid GroupId { get; set; }
    public string ActionCode { get; set; } = "";

    /// <summary>Who did it: the text passed with the command, or "system" for the broker.</summary>
    public string Actor { get; set; } = "";

    public DateTime At { get; set; }
}

/// <summary>Subtype of a REWOUND action: the topic and where the group was sent.</summary>
internal sealed class Rewind
{
    public Guid ActionId { get; set; }
    public Guid TopicId { get; set; }
    public string TargetCode { get; set; } = "";
}

/// <summary>Subtype of a rewind to a time: the time.</summary>
internal sealed class RewindTime
{
    public Guid ActionId { get; set; }
    public DateTime AtUtc { get; set; }
}

/// <summary>One partition a rewind reset: from where to where, and the MSG 5 state it cleared.</summary>
internal sealed class RewindPartition
{
    public Guid ActionId { get; set; }
    public Guid PartitionId { get; set; }
    public long FromCommitted { get; set; }
    public long ToOffset { get; set; }
    public int StragglersSkipped { get; set; }
    public int RetriesCleared { get; set; }
    public int ParksCleared { get; set; }
}

/// <summary>A descendant partition (of a split or merge) that waited for a parent the rewind reset.</summary>
internal sealed class RewindWaitingPartition
{
    public Guid ActionId { get; set; }
    public Guid PartitionId { get; set; }
}

/// <summary>Subtype of a SUPERSEDED dead-letter action: the letter a rewind resolved, and that rewind.</summary>
internal sealed class DeadLetterSupersede
{
    public Guid ActionId { get; set; }
    public Guid DeadLetterActionId { get; set; }
    public Guid RewindActionId { get; set; }
}

/// <summary>Subtype of a START_POSITION action: the topic a group started reading, and where.</summary>
internal sealed class StartPosition
{
    public Guid ActionId { get; set; }
    public Guid TopicId { get; set; }
    public string PositionCode { get; set; } = "";
}

/// <summary>Subtype of a start position at a time: the time.</summary>
internal sealed class StartPositionTime
{
    public Guid ActionId { get; set; }
    public DateTime AtUtc { get; set; }
}

/// <summary>The offset a start position gave one partition.</summary>
internal sealed class StartPositionPartition
{
    public Guid ActionId { get; set; }
    public Guid PartitionId { get; set; }
    public long Offset { get; set; }
}

/// <summary>A shadow group (a subtype of consumer group): the live group it shadows.</summary>
internal sealed class ShadowGroup
{
    public Guid ShadowGroupId { get; set; }
    public Guid LiveGroupId { get; set; }
}

/// <summary>A group's hidden result topic, where its handlers' results go (a live group with a shadow, or a shadow).</summary>
internal sealed class ResultSink
{
    public Guid GroupId { get; set; }
    public Guid TopicId { get; set; }
}

/// <summary>Subtype of a SHADOW_CREATED action.</summary>
internal sealed class ShadowCreation
{
    public Guid ActionId { get; set; }
    public Guid ShadowGroupId { get; set; }
    public Guid LiveGroupId { get; set; }
}

/// <summary>Subtype of a SHADOW_REMOVED action.</summary>
internal sealed class ShadowRemoval
{
    public Guid ActionId { get; set; }
    public Guid ShadowGroupId { get; set; }
    public Guid LiveGroupId { get; set; }
}

/// <summary>Subtype of a SHADOW_COMPARED action: the report's counts and latency.</summary>
internal sealed class ShadowComparisonRun
{
    public Guid ActionId { get; set; }
    public Guid ShadowGroupId { get; set; }
    public Guid LiveGroupId { get; set; }
    public int Matches { get; set; }
    public int Mismatches { get; set; }
    public int Missing { get; set; }
    public int Extra { get; set; }
    public int Duplicates { get; set; }
    public long LatencyMinMs { get; set; }
    public long LatencyMedianMs { get; set; }
    public long LatencyP95Ms { get; set; }
    public long LatencyMaxMs { get; set; }
}

/// <summary>A header name a comparison ignored.</summary>
internal sealed class ShadowComparisonIgnoredHeader
{
    public Guid ActionId { get; set; }
    public string HeaderName { get; set; } = "";
}

/// <summary>Subtype of a PROMOTED action: the shadow promoted, the live group it retired, the drain timeout and the leases it revoked.</summary>
internal sealed class Promotion
{
    public Guid ActionId { get; set; }
    public Guid ShadowGroupId { get; set; }
    public Guid RetiredLiveGroupId { get; set; }
    public long DrainTimeoutMs { get; set; }
    public int LeasesRevoked { get; set; }
}

/// <summary>The reference codes of group actions and positions, as seeded by the migration.</summary>
internal static class ReplayCodes
{
    public const string Rewound = "REWOUND";
    public const string StartPosition = "START_POSITION";
    public const string ShadowCreated = "SHADOW_CREATED";
    public const string ShadowRemoved = "SHADOW_REMOVED";
    public const string ShadowCompared = "SHADOW_COMPARED";
    public const string Promoted = "PROMOTED";

    public const string Offsets = "OFFSETS";
    public const string Earliest = "EARLIEST";
    public const string Latest = "LATEST";
    public const string Time = "TIME";
}
