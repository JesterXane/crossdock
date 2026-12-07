using System.Globalization;
using Crossdock.Messaging.Autoscaling;
using Crossdock.Messaging.Broker;
using Crossdock.Messaging.Topics;

namespace Crossdock.Messaging.Groups;

/// <summary>
/// The consumer-lag growth signal of the auto-scaler (MSG 4). For every group reading the topic, it samples the partition's
/// lag (log end − committed − acked above committed − held messages of parked keys) each time the auto-scaler asks, and takes the growth as the moving
/// average of lag added per second over the topic's window, floored at 0. The load ratio is the highest growth among the
/// groups divided by <see cref="AutoscaleSettings.SplitLagGrowthPerSecond"/>.
/// </summary>
internal sealed class ConsumerLagSignal(GroupCoordinator coordinator) : IAutoscaleSignal
{
    public const string SignalName = "lag";

    private readonly Lock _lock = new();
    private readonly Dictionary<(Guid Group, Guid Partition), List<(long AtMs, long Lag)>> _history = [];
    private readonly Dictionary<Guid, LagReading> _last = [];

    public string Name => SignalName;

    public double LoadRatio(TopicLog topic, PartitionHandle partition, AutoscaleSettings settings, long nowMs)
    {
        var groups = coordinator.GroupsReading(topic.Id);
        lock (_lock)
        {
            LagReading? top = null;
            foreach (var group in groups)
            {
                // Held messages of parked keys are lag, but splitting cannot help them: the growth ignores them (MSG 5).
                var lag = Math.Max(0, coordinator.Lag(group, partition) - coordinator.HeldIn(group, partition.Id));
                var key = (group, partition.Id);
                if (!_history.TryGetValue(key, out var samples))
                    _history[key] = samples = [];
                samples.Add((nowMs, lag));
                samples.RemoveAll(s => s.AtMs < nowMs - settings.WindowMs);

                var (firstAt, firstLag) = samples[0];
                var seconds = (nowMs - firstAt) / 1000.0;
                var growth = seconds >= 1 ? Math.Max(0, (lag - firstLag) / seconds) : 0;
                if (top is null || growth > top.GrowthPerSecond)
                    top = new LagReading(group, lag, growth, settings.SplitLagGrowthPerSecond);
            }

            if (top is null)
            {
                _last.Remove(partition.Id);
                return 0;
            }

            _last[partition.Id] = top;
            return top.GrowthPerSecond / settings.SplitLagGrowthPerSecond;
        }
    }

    /// <summary>The numbers behind the last ratio of a partition, for the decision log; null when no group reads it.</summary>
    public LagReading? Last(Guid partitionId)
    {
        lock (_lock)
            return _last.GetValueOrDefault(partitionId);
    }
}

/// <summary>The fastest-growing group's lag in a partition, and its growth against the split limit.</summary>
internal sealed record LagReading(Guid GroupId, long Lag, double GrowthPerSecond, long LimitPerSecond)
{
    public override string ToString() => string.Create(
        CultureInfo.InvariantCulture,
        $"consumer lag of group {GroupId} is {Lag:N0} messages, growing {GrowthPerSecond:F1} msg/s against a limit of {LimitPerSecond:N0} msg/s");
}
