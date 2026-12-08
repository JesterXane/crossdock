using Crossdock.Messaging.Storage;

namespace Crossdock.Messaging.Groups.DeadLetters;

/// <summary>Limits of the dead-letter commands.</summary>
internal static class DeadLetterLimits
{
    /// <summary>The longest reason text a filter matches with.</summary>
    public const int MaxReasonFilterLength = 1024;

    /// <summary>The longest reason a nack can give; a longer one is cut.</summary>
    public const int MaxReasonDetailBytes = 4096;
}

/// <summary>Which dead-letter queue a command acts on.</summary>
internal abstract record DeadLetterTarget
{
    /// <summary>The DLQ of a topic or queue the group reads (by its current name).</summary>
    public sealed record Of(SubscriptionTarget Subscription) : DeadLetterTarget
    {
        public override string ToString() => Subscription.ToString()!;
    }

    /// <summary>A DLQ by its own topic name: the way to reach one whose source topic was deleted.</summary>
    public sealed record Named(string DlqTopic) : DeadLetterTarget
    {
        public override string ToString() => $"dead-letter queue '{DlqTopic}'";
    }

    public static DeadLetterTarget Topic(string name) => new Of(new SubscriptionTarget.Topic(name));

    public static DeadLetterTarget Queue(string name) => new Of(new SubscriptionTarget.Queue(name));
}

/// <summary>A time range of dead-lettering: at or after <see cref="From"/>, before <see cref="To"/>.</summary>
internal sealed record DeadLetterTimeRange(DateTimeOffset From, DateTimeOffset To);

/// <summary>
/// Which dead letters a list or redrive takes. Every criterion given must match (AND); a list matches any of its values (OR);
/// an empty filter takes all of them.
/// </summary>
internal sealed record DeadLetterFilter
{
    public static DeadLetterFilter All { get; } = new();

    /// <summary>Only these letters (their <c>__dlq.id</c>).</summary>
    public IReadOnlyList<Guid>? DeadLetterIds { get; init; }

    /// <summary>Only letters with one of these record keys.</summary>
    public IReadOnlyList<byte[]>? Keys { get; init; }

    /// <summary>Only letters dead-lettered in this range.</summary>
    public DeadLetterTimeRange? DeadLetteredIn { get; init; }

    /// <summary>Only letters whose reason code or reason detail contains this text (case ignored).</summary>
    public string? Reason { get; init; }

    /// <summary>Only letters from one of these source partitions.</summary>
    public IReadOnlyList<Guid>? SourcePartitions { get; init; }

    public static DeadLetterFilter One(Guid deadLetterId) => new() { DeadLetterIds = [deadLetterId] };

    public IReadOnlyList<string> Validate()
    {
        var problems = new List<string>();
        if (DeadLetterIds is { Count: 0 } || Keys is { Count: 0 } || SourcePartitions is { Count: 0 })
            problems.Add("a filter list must not be empty (leave it out to match all).");
        if (DeadLetteredIn is { } range && range.From >= range.To)
            problems.Add("the time range must start before it ends.");
        if (Reason is not null && (Reason.Length == 0 || Reason.Length > DeadLetterLimits.MaxReasonFilterLength))
            problems.Add($"the reason text must be 1 to {DeadLetterLimits.MaxReasonFilterLength} characters.");
        return problems;
    }

    public bool Matches(DecodedDeadLetter letter)
    {
        var h = letter.Headers;
        if (DeadLetterIds is not null && !DeadLetterIds.Contains(h.Id))
            return false;
        if (Keys is not null && (letter.Original.Key is not { } key || !Keys.Any(k => k.AsSpan().SequenceEqual(key))))
            return false;
        if (DeadLetteredIn is { } range && (letter.DeadLetteredAtMs < range.From.ToUnixTimeMilliseconds() || letter.DeadLetteredAtMs >= range.To.ToUnixTimeMilliseconds()))
            return false;
        if (Reason is not null && !DeadLetterFormat.Code(h.Reason).Contains(Reason, StringComparison.OrdinalIgnoreCase)
            && !(h.Detail?.Contains(Reason, StringComparison.OrdinalIgnoreCase) ?? false))
            return false;
        return SourcePartitions is null || SourcePartitions.Contains(h.SourcePartitionId);
    }
}

/// <summary>Where a dead letter is now.</summary>
internal enum DeadLetterStatus
{
    /// <summary>Waiting for an operator: it can be redriven or discarded.</summary>
    Open,

    /// <summary>A redrive sent it back to its subscription; it is not processed yet.</summary>
    Redriving,

    /// <summary>Done: processed after a redrive, discarded, or sent back to the DLQ as a new letter after a redrive failed again.</summary>
    Resolved,
}

/// <summary>A dead letter as listed: the original message, why and where from, and its status.</summary>
internal sealed record DeadLetter(
    Guid Id,
    long DlqOffset,
    DateTimeOffset DeadLetteredAt,
    LogRecord Original,
    FailureKind Reason,
    string? Detail,
    int Attempts,
    Guid SourceTopicId,
    Guid SourcePartitionId,
    long SourceOffset,
    string? RoutingKey,
    Guid? FromRedrive,
    DeadLetterStatus Status,
    bool KeyParkedOnIt);

/// <summary>A dead-letter queue of a group.</summary>
internal sealed record DeadLetterQueueInfo(Guid GroupId, Guid SourceTopicId, Guid DlqTopicId, string DlqTopic, string? SourceTopic);

// ---- Commands ----

/// <summary>Lists a DLQ's dead letters that match the filter, oldest first.</summary>
internal sealed record ListDeadLetters(string Group, DeadLetterTarget Target, DeadLetterFilter? Filter = null, bool IncludeResolved = false) : IGroupCommand;

/// <summary>One dead letter, by its id.</summary>
internal sealed record InspectDeadLetter(string Group, DeadLetterTarget Target, Guid DeadLetterId) : IGroupCommand;

/// <summary>
/// Sends the open dead letters that match the filter back to the subscription, for this group only. They are delivered from
/// the DLQ in key order, once each; a parked key resumes once its letter is processed.
/// </summary>
internal sealed record RedriveDeadLetters(string Group, DeadLetterTarget Target, DeadLetterFilter Filter) : IGroupCommand;

/// <summary>Releases a parked key: its dead letter is skipped (it stays open) and its held messages resume in order.</summary>
internal sealed record ReleaseKey(string Group, DeadLetterTarget Target, byte[] Key) : IGroupCommand;

/// <summary>Discards an open dead letter: it is resolved without being processed.</summary>
internal sealed record DiscardDeadLetter(string Group, DeadLetterTarget Target, Guid DeadLetterId) : IGroupCommand;

/// <summary>The listed dead-letter queues of a group.</summary>
internal sealed record ListDeadLetterQueues(string Group) : IGroupCommand;

// ---- Results ----

/// <summary>A redrive: its audit action and the letters it sent back.</summary>
internal sealed record Redriven(Guid ActionId, IReadOnlyList<Guid> DeadLetterIds);

/// <summary>A released key: the audit action, the partition it was parked in and the letter skipped.</summary>
internal sealed record KeyReleased(Guid ActionId, Guid PartitionId, Guid DeadLetterId);

/// <summary>A discarded letter and its audit action.</summary>
internal sealed record Discarded(Guid ActionId, Guid DeadLetterId);

internal enum DeadLetterErrorCode
{
    /// <summary>No group has that name.</summary>
    GroupNotFound,

    /// <summary>No topic, queue or dead-letter queue has that name.</summary>
    TargetNotFound,

    /// <summary>The group has no dead-letter queue for that target (nothing was ever dead-lettered there).</summary>
    NoDeadLetterQueue,

    /// <summary>The filter is not valid.</summary>
    InvalidFilter,

    /// <summary>No open dead letter matches the filter.</summary>
    NothingToRedrive,

    /// <summary>The source topic was deleted: its letters can be listed and discarded but not redriven.</summary>
    SourceGone,

    /// <summary>The group no longer reads the source topic.</summary>
    NotSubscribed,

    /// <summary>No dead letter has that id.</summary>
    DeadLetterNotFound,

    /// <summary>The letter is resolved already.</summary>
    AlreadyResolved,

    /// <summary>The letter is being redriven.</summary>
    RedriveInProgress,

    /// <summary>A key is parked on the letter: release the key first.</summary>
    KeyParked,

    /// <summary>The key is not parked.</summary>
    KeyNotParked,

    /// <summary>The dead letter (or a parked key's letter) is not fully in the DLQ yet (appended, not yet audited); try again in a moment.</summary>
    DeadLetterPending,
}

/// <summary>An expected failure of a dead-letter command. Nothing was changed when it is returned.</summary>
internal sealed record DeadLetterError(DeadLetterErrorCode Code, string Message);
