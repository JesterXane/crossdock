using Crossdock.Contracts;
using Crossdock.Messaging.Broker;
using Crossdock.Messaging.Storage;

namespace Crossdock.Messaging.Groups;

/// <summary>
/// A live member of a consumer group, in this process (network clients come in MSG 19). Every call counts as a heartbeat;
/// a member that makes no call for the session timeout is declared dead. Thread-safe.
/// </summary>
internal sealed class GroupMember(GroupRuntime group, string memberId, string? instanceId)
{
    public string Id => memberId;

    public string? InstanceId => instanceId;

    public string Group => group.Name;

    public Guid GroupId => group.Id;

    /// <summary>True when the member belongs to a shadow group (MSG 6).</summary>
    public bool IsShadow => group.IsShadow;

    /// <summary>Leases up to <paramref name="max"/> messages now (at most one per key); an empty list when none is ready.</summary>
    public Result<IReadOnlyList<GroupDelivery>, ConsumerError> Poll(int max = 500) => group.Poll(memberId, max);

    /// <summary>How often <see cref="PollAsync"/> looks again while it waits, on the group's clock.</summary>
    public static readonly TimeSpan PollInterval = TimeSpan.FromMilliseconds(2);

    /// <summary>
    /// Polls until at least one message is ready or <paramref name="wait"/> passes. Both the wait and the pauses between
    /// polls are measured on the broker's <see cref="TimeProvider"/>, so on a simulated clock the wait passes only as that
    /// clock moves.
    /// </summary>
    public async Task<Result<IReadOnlyList<GroupDelivery>, ConsumerError>> PollAsync(int max, TimeSpan wait, CancellationToken cancellationToken = default)
    {
        var time = group.Clock;
        var deadline = time.GetUtcNow() + wait;
        while (true)
        {
            var result = group.Poll(memberId, max);
            if (result.IsFailure || result.Value.Count > 0)
                return result;
            var remaining = deadline - time.GetUtcNow();
            if (remaining <= TimeSpan.Zero)
                return result;
            await Task.Delay(remaining < PollInterval ? remaining : PollInterval, time, cancellationToken);
        }
    }

    /// <summary>Acks the deliveries; returns once their progress is appended to <c>__consumer_offsets</c>.</summary>
    public Task<Result<int, ConsumerError>> AckAsync(IReadOnlyList<GroupDelivery> deliveries, CancellationToken cancellationToken = default) =>
        group.AckAsync(memberId, deliveries, cancellationToken);

    public Task<Result<int, ConsumerError>> AckAsync(GroupDelivery delivery, CancellationToken cancellationToken = default) =>
        group.AckAsync(memberId, [delivery], cancellationToken);

    /// <summary>
    /// Gives a delivery back as a failed attempt, saved before this returns: delivered again after <paramref name="delay"/>
    /// when one is given, or else after the subscription's retry backoff. At the retry policy's most attempts it is in the
    /// dead-letter queue, with <paramref name="reason"/>, when this returns, and its key is parked. MSG 9: with
    /// <paramref name="retryable"/> false it is in the dead-letter queue when this returns, whatever its attempt.
    /// </summary>
    public Task<Result<GroupDelivery, ConsumerError>> NackAsync(
        GroupDelivery delivery, TimeSpan? delay = null, string? reason = null, CancellationToken cancellationToken = default, bool retryable = true) =>
        group.NackAsync(memberId, delivery, delay, reason, cancellationToken, retryable);

    /// <summary>Extends a delivery's lease to <paramref name="extension"/> from now.</summary>
    public Result<DateTimeOffset, ConsumerError> ExtendLease(GroupDelivery delivery, TimeSpan extension) => group.ExtendLease(memberId, delivery, extension);

    public Result<bool, ConsumerError> Heartbeat() => group.Heartbeat(memberId);

    public Result<MemberAssignment, ConsumerError> Assignment() => group.Assignment(memberId);

    /// <summary>
    /// MSG 6: records the handler's result for a delivery it holds, keyed by the source message's position, in the group's
    /// result sink (live groups with a shadow, and shadows); the comparison joins live and shadow results on it. Returns true
    /// when recorded, false when the group has no sink. Headers may not start with <c>__result.</c>.
    /// </summary>
    public Task<Result<bool, ConsumerError>> EmitResultAsync(
        GroupDelivery delivery, byte[]? key, byte[]? value, IReadOnlyList<RecordHeader>? headers = null, CancellationToken cancellationToken = default) =>
        group.EmitResultAsync(memberId, delivery, key, value, headers, cancellationToken);

    /// <summary>Publishes for the handler. A shadow's member may publish only to its result sink (MSG 6).</summary>
    public Task<Result<PublishResult, ConsumerError>> PublishAsync(string topic, IReadOnlyList<AppendRecord> records, CancellationToken cancellationToken = default) =>
        group.PublishAsync(memberId, topic, records, cancellationToken);

    /// <summary>
    /// Sends a group command through this member's handle: <paramref name="handle"/> runs it (in the caller's scope) unless
    /// the member is a shadow's and the command names another group or touches its live group, which is refused (MSG 6).
    /// </summary>
    public async Task<Result<T, ConsumerError>> SendAsync<T>(IGroupCommand command, Func<IGroupCommand, Task<T>> handle)
        where T : notnull
    {
        var allowed = group.Authorize(memberId, command);
        if (allowed.IsFailure)
            return Result<T, ConsumerError>.Failure(allowed.Error);
        return Result<T, ConsumerError>.Success(await handle(command));
    }

    /// <summary>Leaves the group gracefully: the group rebalances at once and this member's leased messages are delivered again.</summary>
    public bool Leave() => group.Leave(memberId);
}
