using Crossdock.Contracts;
using Crossdock.Messaging.Broker;
using Crossdock.Messaging.Groups.Shadows;
using Crossdock.Messaging.Storage;
using Crossdock.Messaging.Topics;
using Microsoft.Extensions.Logging;

namespace Crossdock.Messaging.Groups;

/// <summary>
/// Shadows (MSG 6): the shadow flag, the result sink, the isolation of a shadow's publishes, and the drain and close of a
/// promotion.
/// </summary>
/// <remarks>
/// A shadow group runs like any group, with its own offsets: it never slows or changes its live group. Its deliveries carry
/// <see cref="GroupDelivery.IsShadow"/>. Handlers of a live group with a shadow, and of the shadow, emit their results with
/// <see cref="EmitResultAsync"/>; each goes to the group's result sink, keyed by the source message's position. A shadow's
/// member may publish only to its result sink.
/// </remarks>
internal sealed partial class GroupRuntime
{
    private volatile bool _isShadow;
    private volatile TopicLog? _resultSink;
    private volatile bool _draining;
    private volatile bool _closed;
    private TaskCompletionSource? _noLeases;

    /// <summary>True for a shadow group (its deliveries carry the flag; its publishes are restricted).</summary>
    public bool IsShadow => _isShadow;

    /// <summary>The group's result sink: set for a live group with a shadow and for a shadow; null otherwise.</summary>
    public TopicLog? ResultSink => _resultSink;

    /// <summary>True while a promotion drains the group: its members get nothing new.</summary>
    public bool IsDraining => _draining;

    /// <summary>True once a promotion closed the group: its members are gone, it delivers nothing more.</summary>
    public bool IsClosed => _closed;

    /// <summary>Sets the group's shadow flag and result sink (at start, and when a shadow is created or removed).</summary>
    public void SetShadowState(bool isShadow, TopicLog? resultSink)
    {
        _isShadow = isShadow;
        _resultSink = resultSink;
    }

    /// <summary>
    /// Records a handler's result for a delivery leased to the member: appended to the group's result sink, keyed by the
    /// source message's position. Returns true when it was recorded, false when the group has no sink (no shadow compares
    /// it). Handler headers may not use the reserved <c>__result.</c> prefix.
    /// </summary>
    public async Task<Result<bool, ConsumerError>> EmitResultAsync(
        string memberId, GroupDelivery delivery, byte[]? key, byte[]? value, IReadOnlyList<RecordHeader>? headers, CancellationToken cancellationToken = default)
    {
        if (!ResultRecords.HeadersAllowed(headers))
            return Result<bool, ConsumerError>.Failure(new ConsumerError(ConsumerErrorCode.ReservedHeader, $"Result headers may not start with '{ResultRecords.ReservedHeaderPrefix}'."));
        SourcePosition source;
        long now;
        lock (_lock)
        {
            if (!_members.TryGetValue(memberId, out var member))
                return Gone<bool>(memberId);
            now = NowMs();
            member.LastHeartbeatMs = now;
            if (Leased(member, delivery) is not { } leased)
                return Stale<bool>(delivery);
            source = delivery.Redrive is { } redrive
                ? new SourcePosition(redrive.SourceTopicId, redrive.SourcePartitionId, redrive.SourceOffset)
                : new SourcePosition(leased.Partition.Topic.Topic.Id, delivery.PartitionId, delivery.Offset);
        }

        if (_resultSink is not { } sink)
            return Result<bool, ConsumerError>.Success(false);
        var published = await sink.PublishAsync([ResultRecords.Encode(source, key, value, headers, now)], cancellationToken);
        return published.IsFailure
            ? Result<bool, ConsumerError>.Failure(new ConsumerError(ConsumerErrorCode.PublishFailed, published.Error.Message))
            : Result<bool, ConsumerError>.Success(true);
    }

    /// <summary>
    /// Publishes records for a member's handler. A shadow's member may publish only to its result sink; a live member to any
    /// topic but the broker's internal ones.
    /// </summary>
    public async Task<Result<PublishResult, ConsumerError>> PublishAsync(string memberId, string topic, IReadOnlyList<AppendRecord> records, CancellationToken cancellationToken = default)
    {
        lock (_lock)
        {
            if (!_members.TryGetValue(memberId, out var member))
                return Gone<PublishResult>(memberId);
            member.LastHeartbeatMs = NowMs();
        }

        if (_isShadow)
        {
            if (_resultSink is not { } sink || sink.Name != topic)
            {
                LogShadowPublishRefused(_logger, Name, memberId, topic);
                return Result<PublishResult, ConsumerError>.Failure(new ConsumerError(
                    ConsumerErrorCode.ShadowRefused, $"Group '{Name}' is a shadow: it may publish only to its result sink, not to '{topic}'."));
            }
        }
        else if (TopicNames.IsReserved(topic))
        {
            return Result<PublishResult, ConsumerError>.Failure(new ConsumerError(ConsumerErrorCode.PublishFailed, $"'{topic}' is an internal topic."));
        }

        var published = await _services.Broker.PublishAsync(topic, records, cancellationToken);
        return published.IsFailure
            ? Result<PublishResult, ConsumerError>.Failure(new ConsumerError(ConsumerErrorCode.PublishFailed, published.Error.Message))
            : Result<PublishResult, ConsumerError>.Success(published.Value);
    }

    /// <summary>Refuses a command sent through a shadow member's handle that names another group or touches its live group.</summary>
    public Result<bool, ConsumerError> Authorize(string memberId, IGroupCommand command)
    {
        lock (_lock)
        {
            if (!_members.ContainsKey(memberId))
                return Gone<bool>(memberId);
        }

        if (_isShadow && (command.Group != Name || command.TouchesLiveGroup))
        {
            LogShadowCommandRefused(_logger, Name, memberId, command.GetType().Name, command.Group);
            return Result<bool, ConsumerError>.Failure(new ConsumerError(
                ConsumerErrorCode.ShadowRefused, $"Group '{Name}' is a shadow: its members may not send {command.GetType().Name} for '{command.Group}'."));
        }

        return Result<bool, ConsumerError>.Success(true);
    }

    /// <summary>Starts a promotion's drain: members get nothing new; they can still ack, nack and extend what they hold.</summary>
    public void BeginDrain()
    {
        lock (_lock)
            _draining = true;
    }

    /// <summary>The messages leased right now, in every partition.</summary>
    public int LeasedCount()
    {
        lock (_lock)
            return LeasedCountLocked();
    }

    /// <summary>
    /// Completes once no message is leased (at once when none is): a promotion's drain waits on it, with its timeout on the
    /// broker's <see cref="TimeProvider"/>, instead of polling.
    /// </summary>
    public Task WhenNoLeasesAsync()
    {
        lock (_lock)
        {
            if (LeasedCountLocked() == 0)
                return Task.CompletedTask;
            _noLeases ??= new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
            return _noLeases.Task;
        }
    }

    private int LeasedCountLocked() => _partitions.Values.Sum(p => p.InFlight.Count);

    /// <summary>Under the lock, after leases were removed: wakes a drain waiting for none to be left.</summary>
    private void LeaseRemoved()
    {
        if (_noLeases is { } waiting && LeasedCountLocked() == 0)
        {
            _noLeases = null;
            waiting.TrySetResult();
        }
    }

    /// <summary>
    /// Closes the group for a promotion: every lease still out is revoked (not a failed attempt; the promoted group delivers
    /// it again) and every member is removed (its later calls are refused). Returns the leases revoked and the snapshots to
    /// write before the switch (failed attempts not yet saved).
    /// </summary>
    public (int Revoked, IReadOnlyList<Write> Writes) Close()
    {
        lock (_lock)
        {
            _draining = true;
            _closed = true;
            var revoked = 0;
            foreach (var partition in _partitions.Values)
            {
                revoked += partition.InFlight.Count;
                partition.InFlight.Clear();
            }

            foreach (var member in _members.Values)
            {
                member.Gone = true;
                member.InFlightCount = 0;
            }

            _members.Clear();
            _instances.Clear();
            LeaseRemoved();
            LogClosed(_logger, Name, revoked);
            return (revoked, [.. _partitions.Values.Where(p => p.Dirty && !p.Paused).OrderBy(p => p.Redrive is null ? 1 : 0).Select(Snapshot)]);
        }
    }

    [LoggerMessage(Level = LogLevel.Warning, Message = "Group {Group} is a shadow: member {Member} may not publish to {Topic}; refused.")]
    private static partial void LogShadowPublishRefused(ILogger logger, string group, string member, string topic);

    [LoggerMessage(Level = LogLevel.Warning, Message = "Group {Group} is a shadow: member {Member} may not send {Command} for group {Target}; refused.")]
    private static partial void LogShadowCommandRefused(ILogger logger, string group, string member, string command, string target);

    [LoggerMessage(Level = LogLevel.Information, Message = "Group {Group} closed for a promotion; {Revoked} leases revoked.")]
    private static partial void LogClosed(ILogger logger, string group, int revoked);
}
