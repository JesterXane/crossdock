namespace Crossdock.Messaging.Data.Entities;

// Consumer groups (MSG 4). Live membership, heartbeats and assignments are kept in memory and rebuilt on restart; committed
// offsets and acks are records of the internal topic __consumer_offsets, not rows.

/// <summary>A consumer group. Its name is the business key.</summary>
internal sealed class ConsumerGroup
{
    public Guid Id { get; set; }
    public string Name { get; set; } = "";
    public DateTime CreatedAt { get; set; }
}

/// <summary>A group's settings: every group has a row, created with the defaults.</summary>
internal sealed class GroupSettings
{
    public Guid GroupId { get; set; }

    /// <summary>A member with no heartbeat for this long is declared dead and its unacked messages are redelivered (45,000).</summary>
    public long SessionTimeoutMs { get; set; }

    /// <summary>How long a delivered message stays leased to its member before it is redelivered (30,000).</summary>
    public long VisibilityTimeoutMs { get; set; }

    /// <summary>The most keys one member processes at once, across its partitions (1,000).</summary>
    public int MaxKeysInFlight { get; set; }
}

/// <summary>A topic the group reads. A queue is subscribed through its topic (<c>__queue.&lt;name&gt;</c>).</summary>
internal sealed class GroupSubscription
{
    public Guid GroupId { get; set; }
    public Guid TopicId { get; set; }
}

/// <summary>
/// Subtype: a static member of the group, known by its instance id. A member that rejoins with the same instance id within
/// the session timeout keeps its partitions.
/// </summary>
internal sealed class GroupStaticMember
{
    public Guid GroupId { get; set; }
    public string InstanceId { get; set; } = "";
}

/// <summary>
/// How a subscription retries a failing message (MSG 5). Every subscription has a row: the defaults are written when the
/// group subscribes, and the migration backfilled the subscriptions that existed. Deleted with its subscription.
/// </summary>
internal sealed class SubscriptionRetryPolicy
{
    public Guid GroupId { get; set; }
    public Guid TopicId { get; set; }

    /// <summary>How many failed attempts (nacks or visibility-timeout expiries) a message gets before it is dead-lettered (5).</summary>
    public int MaxAttempts { get; set; }

    /// <summary>The backoff after the first failed attempt, in milliseconds (1,000). The wait is random from 0 to the backoff.</summary>
    public long InitialBackoffMs { get; set; }

    /// <summary>What the backoff is multiplied by after each further failed attempt (2).</summary>
    public double BackoffMultiplier { get; set; }

    /// <summary>The cap on the backoff, in milliseconds (60,000).</summary>
    public long MaxBackoffMs { get; set; }
}
