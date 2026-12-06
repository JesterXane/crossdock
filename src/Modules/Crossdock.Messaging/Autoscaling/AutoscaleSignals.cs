using Crossdock.Messaging.Broker;
using Crossdock.Messaging.Topics;

namespace Crossdock.Messaging.Autoscaling;

/// <summary>
/// A load signal the auto-scaler weighs. The built-in signals are write bytes per second, messages per second and consumer-lag
/// growth (<see cref="Groups.ConsumerLagSignal"/>, MSG 4); more can be registered in DI.
/// </summary>
/// <remarks>
/// A signal reports a partition's load as a ratio of its split limit: 1 means at the limit. The auto-scaler splits a partition
/// when its highest ratio stays at or above 1, and merges two adjacent partitions when, for every signal, the sum of their
/// ratios stays under the merge ratio, so a signal's load must be additive across partitions.
/// </remarks>
internal interface IAutoscaleSignal
{
    /// <summary>A short name for the decision log, such as "bytes".</summary>
    string Name { get; }

    double LoadRatio(TopicLog topic, PartitionHandle partition, AutoscaleSettings settings, long nowMs);
}

/// <summary>Write bytes per second (moving average over the window) against the split limit.</summary>
internal sealed class WriteBytesSignal : IAutoscaleSignal
{
    public const string SignalName = "bytes";

    public string Name => SignalName;

    public double LoadRatio(TopicLog topic, PartitionHandle partition, AutoscaleSettings settings, long nowMs) =>
        partition.Load.Rates(nowMs, settings.WindowMs).BytesPerSecond / settings.SplitBytesPerSecond;
}

/// <summary>Messages per second (moving average over the window) against the split limit.</summary>
internal sealed class WriteMessagesSignal : IAutoscaleSignal
{
    public const string SignalName = "messages";

    public string Name => SignalName;

    public double LoadRatio(TopicLog topic, PartitionHandle partition, AutoscaleSettings settings, long nowMs) =>
        partition.Load.Rates(nowMs, settings.WindowMs).MessagesPerSecond / settings.SplitMessagesPerSecond;
}
