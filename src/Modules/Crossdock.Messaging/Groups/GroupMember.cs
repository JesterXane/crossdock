using System.Diagnostics;
using Crossdock.Contracts;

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

    /// <summary>Leases up to <paramref name="max"/> messages now (at most one per key); an empty list when none is ready.</summary>
    public Result<IReadOnlyList<GroupDelivery>, ConsumerError> Poll(int max = 500) => group.Poll(memberId, max);

    /// <summary>Polls until at least one message is ready or <paramref name="wait"/> passes (real time).</summary>
    public async Task<Result<IReadOnlyList<GroupDelivery>, ConsumerError>> PollAsync(int max, TimeSpan wait, CancellationToken cancellationToken = default)
    {
        var watch = Stopwatch.StartNew();
        while (true)
        {
            var result = group.Poll(memberId, max);
            if (result.IsFailure || result.Value.Count > 0 || watch.Elapsed >= wait)
                return result;
            await Task.Delay(TimeSpan.FromMilliseconds(2), cancellationToken);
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
    /// dead-letter queue, with <paramref name="reason"/>, when this returns, and its key is parked.
    /// </summary>
    public Task<Result<GroupDelivery, ConsumerError>> NackAsync(
        GroupDelivery delivery, TimeSpan? delay = null, string? reason = null, CancellationToken cancellationToken = default) =>
        group.NackAsync(memberId, delivery, delay, reason, cancellationToken);

    /// <summary>Extends a delivery's lease to <paramref name="extension"/> from now.</summary>
    public Result<DateTimeOffset, ConsumerError> ExtendLease(GroupDelivery delivery, TimeSpan extension) => group.ExtendLease(memberId, delivery, extension);

    public Result<bool, ConsumerError> Heartbeat() => group.Heartbeat(memberId);

    public Result<MemberAssignment, ConsumerError> Assignment() => group.Assignment(memberId);

    /// <summary>Leaves the group gracefully: the group rebalances at once and this member's leased messages are delivered again.</summary>
    public bool Leave() => group.Leave(memberId);
}
