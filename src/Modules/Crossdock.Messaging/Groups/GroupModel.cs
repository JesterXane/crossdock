using Crossdock.Messaging.Groups.Retries;
using Crossdock.Messaging.Topics;

namespace Crossdock.Messaging.Groups;

/// <summary>
/// Group names and static member instance ids use the topic name rules: 1 to 249 characters from a-z, A-Z, 0-9, '.', '_'
/// and '-', and not "." or "..".
/// </summary>
internal static class GroupNames
{
    public const int MaxLength = TopicNames.MaxLength;

    public static bool IsValid(string? name) => TopicNames.IsValid(name);
}

/// <summary>A group's settings (messaging_group_settings). The defaults are the approved MSG 4 values.</summary>
internal sealed record ConsumerGroupSettings
{
    public const long DefaultSessionTimeoutMs = 45_000;
    public const long DefaultVisibilityTimeoutMs = 30_000;
    public const int DefaultMaxKeysInFlight = 1_000;

    public static ConsumerGroupSettings Default { get; } = new();

    /// <summary>A member with no heartbeat for this long is declared dead; its unacked messages are redelivered.</summary>
    public long SessionTimeoutMs { get; init; } = DefaultSessionTimeoutMs;

    /// <summary>How long a delivered message stays leased to its member before it is redelivered, unless the lease is extended.</summary>
    public long VisibilityTimeoutMs { get; init; } = DefaultVisibilityTimeoutMs;

    /// <summary>The most keys one member processes at once, across all its partitions.</summary>
    public int MaxKeysInFlight { get; init; } = DefaultMaxKeysInFlight;

    public IReadOnlyList<string> Validate()
    {
        var problems = new List<string>();
        if (SessionTimeoutMs < 1)
            problems.Add("the session timeout must be positive.");
        if (VisibilityTimeoutMs < 1)
            problems.Add("the visibility timeout must be positive.");
        if (MaxKeysInFlight < 1)
            problems.Add("the most keys in flight must be at least 1.");
        return problems;
    }
}

/// <summary>What a group reads: a topic by name, or a queue (through its topic).</summary>
internal abstract record SubscriptionTarget
{
    public sealed record Topic(string Name) : SubscriptionTarget
    {
        public override string ToString() => $"topic '{Name}'";
    }

    public sealed record Queue(string Name) : SubscriptionTarget
    {
        public override string ToString() => $"queue '{Name}'";
    }
}

/// <summary>
/// A topic a group reads; <see cref="Queue"/> is the queue's name when the topic is a queue's. <see cref="Retry"/> is the
/// subscription's retry policy (messaging_subscription_retry_policies).
/// </summary>
internal sealed record GroupSubscriptionInfo(Guid TopicId, string TopicName, string? Queue)
{
    public RetryPolicy Retry { get; init; } = RetryPolicy.Default;
}

/// <summary>A consumer group as stored: settings, subscriptions and static members.</summary>
internal sealed record GroupDefinition(
    Guid Id, string Name, DateTime CreatedAt, ConsumerGroupSettings Settings, IReadOnlyList<GroupSubscriptionInfo> Subscriptions,
    IReadOnlyList<string> StaticMembers);

// ---- Commands ----

/// <summary>
/// A command on a consumer group, named by <see cref="Group"/>. Sent through a shadow group's member handle (MSG 6), it is
/// refused unless it names the shadow itself and does not touch its live group (<see cref="TouchesLiveGroup"/>).
/// </summary>
internal interface IGroupCommand
{
    /// <summary>The group the command acts on.</summary>
    string Group { get; }

    /// <summary>True when the command changes the live group of the shadow it names (a promotion).</summary>
    bool TouchesLiveGroup => false;
}

/// <summary>Creates a consumer group with the given settings (the defaults when none are given).</summary>
internal sealed record CreateGroup(string Name, ConsumerGroupSettings? Settings = null);

/// <summary>Changes a group's settings. Running members pick them up at once.</summary>
internal sealed record ChangeGroupSettings(string Name, ConsumerGroupSettings Settings) : IGroupCommand
{
    string IGroupCommand.Group => Name;
}

/// <summary>Deletes a group with no live members: its rows, and its committed offsets and acks.</summary>
internal sealed record DeleteGroup(string Name) : IGroupCommand
{
    string IGroupCommand.Group => Name;
}

/// <summary>
/// Makes the group read a topic or a queue. Running members get the new partitions at the next rebalance. <see cref="Start"/>
/// (MSG 6) is a one-time start position: earliest, latest or a time. Given, it is written as the group's first snapshot in
/// every partition (replacing any progress saved from an earlier subscription) and audited; left out, saved progress is kept
/// and a partition with none starts at its earliest offset, as before.
/// </summary>
internal sealed record Subscribe(string Group, SubscriptionTarget Target, Replay.RewindTo? Start = null) : IGroupCommand;

/// <summary>Stops the group reading a topic or a queue. Its committed offsets for that topic are kept.</summary>
internal sealed record Unsubscribe(string Group, SubscriptionTarget Target) : IGroupCommand;

/// <summary>Forgets a static member: the instance id no longer keeps partitions for a returning member.</summary>
internal sealed record RemoveStaticMember(string Group, string InstanceId) : IGroupCommand;

/// <summary>Sets how the group retries the messages of a topic or queue it reads. Running members pick it up at once.</summary>
internal sealed record SetRetryPolicy(string Group, SubscriptionTarget Target, RetryPolicy Policy) : IGroupCommand;

internal sealed record GroupDeleted(Guid Id, string Name);

internal enum GroupErrorCode
{
    /// <summary>The group name or instance id is not valid.</summary>
    InvalidName,

    /// <summary>The settings are not valid.</summary>
    InvalidSettings,

    /// <summary>A group with that name exists already.</summary>
    GroupExists,

    /// <summary>No group has that name.</summary>
    GroupNotFound,

    /// <summary>No topic has that name, or it is an internal topic a group cannot read directly.</summary>
    TopicNotFound,

    /// <summary>No queue has that name.</summary>
    QueueNotFound,

    /// <summary>The group reads that topic or queue already.</summary>
    AlreadySubscribed,

    /// <summary>The group does not read that topic or queue.</summary>
    NotSubscribed,

    /// <summary>The group has no static member with that instance id.</summary>
    StaticMemberNotFound,

    /// <summary>The group has live members, so it cannot be deleted.</summary>
    GroupNotEmpty,

    /// <summary>The retry policy is not valid.</summary>
    InvalidRetryPolicy,

    /// <summary>A subscription's start position is not earliest, latest or a time.</summary>
    InvalidStart,

    /// <summary>The group is a shadow (remove it with RemoveShadow) or a live group with a shadow (MSG 6).</summary>
    HasShadow,
}

/// <summary>An expected failure of a group command. Nothing was changed when it is returned.</summary>
internal sealed record GroupError(GroupErrorCode Code, string Message);
