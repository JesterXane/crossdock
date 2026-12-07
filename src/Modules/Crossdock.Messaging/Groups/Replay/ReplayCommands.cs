using Crossdock.Contracts;
using Crossdock.Infrastructure.ChangeLog;
using Crossdock.Messaging.Broker;
using Crossdock.Messaging.Data;
using Crossdock.Messaging.Groups.Offsets;
using Microsoft.EntityFrameworkCore;

namespace Crossdock.Messaging.Groups.Replay;

/// <summary>
/// The replay commands (MSG 6). A rewind is decided by the running group, then its new snapshots and its marker are appended
/// to <c>__consumer_offsets</c> in one record batch (the rewind happened, or after a crash it did not), then the audit is
/// written from the marker, then the marker is tombstoned. A crash after the batch leaves the marker, and the coordinator
/// writes the audit at startup: the audit always matches what happened.
/// </summary>
internal sealed class ReplayCommands(
    MessagingDbContext db, GroupCommands groups, GroupCoordinator coordinator, MessageBroker broker, GroupActionAudit audit, IActorContext actor, IReplayProbe probe,
    TimeProvider time)
{
    public async Task<Result<GroupRewound, ReplayError>> HandleAsync(RewindGroup command, CancellationToken cancellationToken = default)
    {
        var who = actor.Actor ?? throw new InvalidOperationException("A rewind needs an actor.");
        var groupId = await db.ConsumerGroups.AsNoTracking().Where(g => g.Name == command.Group).Select(g => (Guid?)g.Id).SingleOrDefaultAsync(cancellationToken);
        if (groupId is not { } id)
            return Fail(ReplayErrorCode.GroupNotFound, $"No group is named '{command.Group}'.");
        var resolved = await groups.ResolveAsync(command.Target, cancellationToken);
        if (resolved.IsFailure)
        {
            return Fail(
                resolved.Error.Code == GroupErrorCode.QueueNotFound ? ReplayErrorCode.QueueNotFound : ReplayErrorCode.TopicNotFound, resolved.Error.Message);
        }

        var info = resolved.Value;
        if (!await db.GroupSubscriptions.AsNoTracking().AnyAsync(s => s.GroupId == id && s.TopicId == info.TopicId, cancellationToken))
            return Fail(ReplayErrorCode.NotSubscribed, $"Group '{command.Group}' does not read {command.Target}.");
        if (await broker.GetTopicAsync(info.TopicName, cancellationToken) is not { } topic)
            return Fail(ReplayErrorCode.TopicNotFound, $"Topic '{info.TopicName}' is not open.");

        var targets = RewindPositions.Resolve(topic, command.To);
        if (targets.IsFailure)
            return Fail(Map(targets.Error.Code), targets.Error.Message);
        var runtime = await coordinator.StartAsync(id, cancellationToken)
            ?? throw new InvalidOperationException($"Group '{command.Group}' did not start.");

        var actionId = Guid.CreateVersion7();
        var atMs = time.GetUtcNow().ToUnixTimeMilliseconds();
        RewindMarker? marker = null;
        var offsets = coordinator.Offsets;
        var rewound = await runtime.RewindAsync(
            targets.Value,
            _ => probe.ReachedAsync(IReplayProbe.RewindDecided, cancellationToken),
            outcome =>
            {
                marker = new RewindMarker(
                    actionId, who, atMs, id, info.TopicId, GroupActionAudit.CodeOf(command.To), (command.To as RewindTo.Time)?.At.ToUnixTimeMilliseconds(),
                    outcome.Partitions, outcome.Waiting, [.. outcome.Superseded.Select(s => new SupersededId(s.SourceTopicId, s.DeadLetterId))]);
                return [OffsetWrite.ForMarker(marker.Key, ReplayMarkers.Encode(marker), offsets.VersionOf(marker.Key) + 1)];
            },
            cancellationToken);
        if (rewound.IsFailure)
        {
            return Fail(
                rewound.Error.Code switch
                {
                    RewindFailure.UnknownPartition => ReplayErrorCode.PartitionNotFound,
                    RewindFailure.DuplicatePartition => ReplayErrorCode.DuplicatePartition,
                    _ => ReplayErrorCode.DeadLetterPending,
                },
                rewound.Error.Message);
        }

        await probe.ReachedAsync(IReplayProbe.RewindWritten, cancellationToken);
        await audit.RewoundAsync(marker!, cancellationToken);
        await probe.ReachedAsync(IReplayProbe.RewindAudited, cancellationToken);
        await offsets.WriteAtomicallyAsync([OffsetWrite.ForMarker(marker!.Key, null, offsets.VersionOf(marker.Key) + 1)], cancellationToken);
        return Result<GroupRewound, ReplayError>.Success(new GroupRewound(actionId, id, info.TopicId, rewound.Value));
    }

    private static ReplayErrorCode Map(RewindPositionError error) => error switch
    {
        RewindPositionError.NoPartitions => ReplayErrorCode.NoPartitions,
        RewindPositionError.DuplicatePartition => ReplayErrorCode.DuplicatePartition,
        RewindPositionError.PartitionNotFound => ReplayErrorCode.PartitionNotFound,
        RewindPositionError.PartitionHasNoData => ReplayErrorCode.PartitionHasNoData,
        _ => ReplayErrorCode.OffsetOutOfRange,
    };

    private static Result<GroupRewound, ReplayError> Fail(ReplayErrorCode code, string message) =>
        Result<GroupRewound, ReplayError>.Failure(new ReplayError(code, message));
}
