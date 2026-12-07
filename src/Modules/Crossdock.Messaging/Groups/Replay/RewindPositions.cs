using Crossdock.Contracts;
using Crossdock.Messaging.Broker;
using Crossdock.Messaging.Storage;

namespace Crossdock.Messaging.Groups.Replay;

/// <summary>A partition and the offset to deliver from again.</summary>
internal sealed record PartitionOffset(Guid PartitionId, long Offset);

/// <summary>
/// Where a rewind sends a group in one topic it reads: given offsets in given partitions, or every partition of the topic
/// to its earliest offset, its latest (the log end: skip everything not yet processed), or a time.
/// </summary>
internal abstract record RewindTo
{
    /// <summary>Each named partition to its offset (checked against the partition's log start and end).</summary>
    public sealed record Offsets(IReadOnlyList<PartitionOffset> Positions) : RewindTo;

    /// <summary>Every partition with data to its log start.</summary>
    public sealed record Earliest : RewindTo;

    /// <summary>Every partition with data to its log end.</summary>
    public sealed record Latest : RewindTo;

    /// <summary>Every partition with data to the first offset stamped at or after the time; later messages stamped before it are skipped.</summary>
    public sealed record Time(DateTimeOffset At) : RewindTo;
}

internal enum RewindPositionError
{
    /// <summary>An offsets rewind names no partition.</summary>
    NoPartitions,

    /// <summary>A partition is named more than once.</summary>
    DuplicatePartition,

    /// <summary>A named partition is not a partition of the topic.</summary>
    PartitionNotFound,

    /// <summary>A named partition has no data left (retired, and its log deleted by retention).</summary>
    PartitionHasNoData,

    /// <summary>An offset is below the partition's log start (deleted by retention) or above its end.</summary>
    OffsetOutOfRange,
}

/// <summary>A target the resolver refused; nothing was changed.</summary>
internal sealed record RewindPositionProblem(RewindPositionError Code, string Message);

/// <summary>
/// Turns a <see cref="RewindTo"/> into one <see cref="RewindTarget"/> per partition, checked against each partition's log.
/// Every partition of the topic with data counts, sealed ones (retired by a split or merge) included: a rewind to before a
/// split resets the parent too, and its children wait for it. The end of a sealed partition is its seal; of an active one,
/// its log end. A time is found through the time index (MSG 1), never by a scan; a time before the log start finds the
/// log start, and a time after the last record finds the end.
/// </summary>
internal static class RewindPositions
{
    public static Result<IReadOnlyList<RewindTarget>, RewindPositionProblem> Resolve(TopicLog topic, RewindTo to)
    {
        var targets = new List<RewindTarget>();
        if (to is RewindTo.Offsets offsets)
        {
            if (offsets.Positions.Count == 0)
                return Fail(RewindPositionError.NoPartitions, "An offsets rewind names at least one partition.");
            if (offsets.Positions.Select(p => p.PartitionId).Distinct().Count() != offsets.Positions.Count)
                return Fail(RewindPositionError.DuplicatePartition, "A partition is named more than once.");
            foreach (var position in offsets.Positions)
            {
                if (topic.Layout.Find(position.PartitionId) is not { } info)
                    return Fail(RewindPositionError.PartitionNotFound, $"Topic '{topic.Name}' has no partition {position.PartitionId}.");
                if (Bounds(topic, info.Id, info.Seal?.EndOffset) is not var (start, end))
                    return Fail(RewindPositionError.PartitionHasNoData, $"Partition {position.PartitionId} of topic '{topic.Name}' has no data left.");
                if (position.Offset < start || position.Offset > end)
                {
                    return Fail(RewindPositionError.OffsetOutOfRange,
                        $"Offset {position.Offset} is outside partition {position.PartitionId} of topic '{topic.Name}' ({start} to {end}).");
                }

                targets.Add(new RewindTarget(position.PartitionId, position.Offset));
            }

            return Result<IReadOnlyList<RewindTarget>, RewindPositionProblem>.Success(targets);
        }

        foreach (var info in topic.Layout.Partitions)
        {
            if (Bounds(topic, info.Id, info.Seal?.EndOffset) is not var (start, end))
                continue;
            targets.Add(to switch
            {
                RewindTo.Earliest => new RewindTarget(info.Id, start),
                RewindTo.Latest => new RewindTarget(info.Id, end),
                RewindTo.Time time => AtTime(topic, info.Id, time.At.ToUnixTimeMilliseconds(), start, end),
                _ => throw new ArgumentOutOfRangeException(nameof(to), to, null),
            });
        }

        return Result<IReadOnlyList<RewindTarget>, RewindPositionProblem>.Success(targets);
    }

    /// <summary>The first offset stamped at or after the time, clamped to the partition's bounds.</summary>
    private static RewindTarget AtTime(TopicLog topic, Guid partitionId, long atMs, long start, long end)
    {
        var log = topic.Handle(partitionId)?.Log;
        long offset;
        try
        {
            offset = log?.FindOffsetByTimestamp(atMs) ?? end;
        }
        catch (ObjectDisposedException)
        {
            offset = end;
        }

        return new RewindTarget(partitionId, Math.Clamp(offset, start, end), atMs);
    }

    /// <summary>The partition's log start and end (its seal for a sealed one); null when it has no log left.</summary>
    private static (long Start, long End)? Bounds(TopicLog topic, Guid partitionId, long? sealEnd)
    {
        if (topic.Handle(partitionId)?.Log is not { } log)
            return null;
        try
        {
            var start = log.LogStartOffset;
            var end = sealEnd ?? log.LogEndOffset;
            return start > end ? (end, end) : (start, end);
        }
        catch (ObjectDisposedException)
        {
            return null;
        }
    }

    private static Result<IReadOnlyList<RewindTarget>, RewindPositionProblem> Fail(RewindPositionError code, string message) =>
        Result<IReadOnlyList<RewindTarget>, RewindPositionProblem>.Failure(new RewindPositionProblem(code, message));
}
