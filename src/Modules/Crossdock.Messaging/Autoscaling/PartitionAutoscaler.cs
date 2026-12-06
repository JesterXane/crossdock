using System.Collections.Concurrent;
using System.Diagnostics.Metrics;
using System.Globalization;
using Crossdock.Infrastructure.ChangeLog;
using Crossdock.Messaging.Broker;
using Crossdock.Messaging.Topics;
using Microsoft.Extensions.DependencyInjection;
using Microsoft.Extensions.Hosting;
using Microsoft.Extensions.Logging;

namespace Crossdock.Messaging.Autoscaling;

internal enum AutoscaleAction
{
    Split,
    Merge,
    Declined,
}

internal enum AutoscaleReason
{
    /// <summary>Split: the load stayed at or above a limit for the sustain time.</summary>
    LoadAboveLimit,

    /// <summary>Merge: the combined load of two adjacent partitions stayed under the merge ratio for the sustain time.</summary>
    LoadBelowMergeLimit,

    /// <summary>Split: asked for ahead of time through <see cref="IPartitionPreSplitter"/>.</summary>
    Requested,

    /// <summary>Split: the consumer lag of a group reading the topic grew at or above its limit for the sustain time (MSG 4).</summary>
    LagAboveLimit,

    Cooldown,
    AtMaxPartitions,
    AtMinPartitions,
    HotKey,
    Unbalanced,
    NoSplitPoint,

    /// <summary>The split or merge command returned an error (for example, the partition was sealed meanwhile).</summary>
    CommandFailed,
}

/// <summary>One auto-scaler decision, with the numbers behind it.</summary>
internal sealed record AutoscaleDecision(
    DateTimeOffset At,
    string Topic,
    AutoscaleAction Action,
    AutoscaleReason Reason,
    IReadOnlyList<Guid> Partitions,
    IReadOnlyDictionary<string, double> LoadRatios,
    double BytesPerSecond,
    double MessagesPerSecond,
    IReadOnlyList<ulong> SplitPoints,
    IReadOnlyList<double> Shares,
    double HotKeyShare,
    IReadOnlyList<Guid> Created,
    string Detail)
{
    public double MaxLoadRatio => LoadRatios.Count == 0 ? 0 : LoadRatios.Values.Max();
}

/// <summary>
/// The hook for predictive pre-splitting (a later ticket): ask for a split ahead of time, and read a partition's load
/// history. No forecasting is built here.
/// </summary>
internal interface IPartitionPreSplitter
{
    /// <summary>
    /// Splits a partition now into up to <paramref name="ways"/> children, without waiting for its load to stay above a
    /// limit. Bounds, cooldown, the hot-key guard and the balance check still apply. Returns the decision taken.
    /// </summary>
    Task<AutoscaleDecision?> RequestSplitAsync(string topic, Guid partitionId, int ways, string reason, CancellationToken cancellationToken = default);

    /// <summary>The partition's per-second write load for the last 15 minutes, oldest first; null when there is no such partition.</summary>
    Task<IReadOnlyList<LoadHistoryPoint>?> GetLoadHistoryAsync(string topic, Guid partitionId, CancellationToken cancellationToken = default);
}

/// <summary>
/// The partition auto-scaler. For every open topic with auto-scaling on, it reads each active partition's load signals and:
/// <list type="bullet">
/// <item>splits a partition whose load stayed at or above a limit for the split sustain time (60 s), at the load-weighted
/// median of its sampled key hashes, or up to 4 ways at weighted quantiles when the load is 4× a limit or more;</item>
/// <item>declines that split when one key is 25% or more of the samples (hot key: metric and warning instead), when a side
/// would get less than 30% of the load, when the partition is in its cooldown, or at the topic's maximum;</item>
/// <item>merges two adjacent partitions whose combined load stayed under 25% of the limits for 10 minutes, unless either
/// is in its cooldown or the topic is at its minimum.</item>
/// </list>
/// Every decision is logged with its numbers (structured logging) and kept in <see cref="Decisions"/>. A decline is logged
/// when its reason changes, not on every evaluation. Time comes from <see cref="TimeProvider"/>.
/// </summary>
internal sealed partial class PartitionAutoscaler(
    MessageBroker broker,
    IServiceScopeFactory scopes,
    IEnumerable<IAutoscaleSignal> signals,
    TimeProvider time,
    ILogger<PartitionAutoscaler> logger) : IPartitionPreSplitter
{
    /// <summary>The actor recorded in the change log for the auto-scaler's splits and merges.</summary>
    public const string Actor = "system:messaging-autoscaler";

    public const string MeterName = "Crossdock.Messaging";

    private const int KeptDecisions = 1000;

    private static readonly Meter Meter = new(MeterName);
    private static readonly Counter<long> DecisionCounter = Meter.CreateCounter<long>("crossdock.messaging.autoscale.decisions", description: "Auto-scaler decisions, by action and reason");
    private static readonly Counter<long> HotKeyCounter = Meter.CreateCounter<long>("crossdock.messaging.autoscale.hot_keys", description: "Splits declined because one key dominated the partition");

    private readonly IAutoscaleSignal[] _signals = [.. signals];
    private readonly SemaphoreSlim _evaluating = new(1, 1);
    private readonly Dictionary<Guid, long> _aboveSince = [];
    private readonly Dictionary<(Guid Left, Guid Right), long> _belowSince = [];
    private readonly Dictionary<Guid, AutoscaleReason> _lastDecline = [];
    private readonly Dictionary<(Guid Left, Guid Right), AutoscaleReason> _lastMergeDecline = [];
    private readonly ConcurrentQueue<AutoscaleDecision> _decisions = new();

    /// <summary>The most recent decisions (up to 1,000), oldest first.</summary>
    public IReadOnlyList<AutoscaleDecision> Decisions => [.. _decisions];

    /// <summary>One evaluation of every open topic with auto-scaling on.</summary>
    public async Task EvaluateAsync(CancellationToken cancellationToken = default)
    {
        await _evaluating.WaitAsync(cancellationToken);
        try
        {
            var topics = broker.OpenTopics.ToList();
            Prune(topics.SelectMany(t => t.Map.Active).Select(h => h.Id).ToHashSet());
            foreach (var topic in topics)
            {
                if (!topic.IsClosed && topic.Definition.Autoscale is { } settings)
                    await EvaluateTopicAsync(topic, settings, cancellationToken);
            }
        }
        finally
        {
            _evaluating.Release();
        }
    }

    private async Task EvaluateTopicAsync(TopicLog topic, AutoscaleSettings settings, CancellationToken cancellationToken)
    {
        var now = NowMs();
        var active = topic.Map.Active;
        var loads = active.ToDictionary(h => h.Id, h => Ratios(topic, h, settings, now));

        var split = false;
        foreach (var handle in active)
        {
            var ratios = loads[handle.Id];
            if (ratios.Values.Max() >= 1)
            {
                _aboveSince.TryAdd(handle.Id, now);
            }
            else
            {
                _aboveSince.Remove(handle.Id);
                _lastDecline.Remove(handle.Id);
            }

            if (_aboveSince.TryGetValue(handle.Id, out var since) && now - since >= settings.SplitSustainMs)
            {
                // A split driven by consumer lag (the lag ratio is the highest) is logged as such, with the lag numbers.
                var reason = ratios.GetValueOrDefault(Groups.ConsumerLagSignal.SignalName) >= ratios.Values.Max() ? AutoscaleReason.LagAboveLimit : AutoscaleReason.LoadAboveLimit;
                split |= await TrySplitAsync(topic, settings, handle, ratios, null, reason, cancellationToken) is { Action: AutoscaleAction.Split };
            }
        }

        if (split)
            return; // the map changed: merges are weighed on the next evaluation

        for (var i = 0; i + 1 < active.Count; i++)
        {
            var (left, right) = (active[i], active[i + 1]);
            var combined = loads[left.Id].ToDictionary(kv => kv.Key, kv => kv.Value + loads[right.Id][kv.Key]);
            var key = (left.Id, right.Id);
            if (combined.Values.Max() < settings.MergeLoadRatio)
            {
                _belowSince.TryAdd(key, now);
            }
            else
            {
                _belowSince.Remove(key);
                _lastMergeDecline.Remove(key);
            }

            if (_belowSince.TryGetValue(key, out var since) && now - since >= settings.MergeSustainMs
                && await TryMergeAsync(topic, settings, left, right, combined, cancellationToken) is { Action: AutoscaleAction.Merge })
            {
                i++; // the right partition is gone; the next pair starts after it
            }
        }
    }

    private Dictionary<string, double> Ratios(TopicLog topic, PartitionHandle handle, AutoscaleSettings settings, long now) =>
        _signals.ToDictionary(s => s.Name, s => s.LoadRatio(topic, handle, settings, now));

    /// <summary>Forgets state about partitions that are no longer active in any open topic.</summary>
    private void Prune(HashSet<Guid> ids)
    {
        foreach (var id in _aboveSince.Keys.Where(id => !ids.Contains(id)).ToList())
            _aboveSince.Remove(id);
        foreach (var id in _lastDecline.Keys.Where(id => !ids.Contains(id)).ToList())
            _lastDecline.Remove(id);
        foreach (var pair in _belowSince.Keys.Where(p => !ids.Contains(p.Left) || !ids.Contains(p.Right)).ToList())
            _belowSince.Remove(pair);
        foreach (var pair in _lastMergeDecline.Keys.Where(p => !ids.Contains(p.Left) || !ids.Contains(p.Right)).ToList())
            _lastMergeDecline.Remove(pair);
    }

    private async Task<AutoscaleDecision?> TrySplitAsync(
        TopicLog topic, AutoscaleSettings settings, PartitionHandle handle, Dictionary<string, double> ratios, int? requestedWays,
        AutoscaleReason reason, CancellationToken cancellationToken)
    {
        var now = NowMs();
        var info = handle.Info;
        var rates = handle.Load.Rates(now, settings.WindowMs);
        var maxRatio = ratios.Count == 0 ? 0 : ratios.Values.Max();
        AutoscaleDecision Decide(AutoscaleAction action, AutoscaleReason why, string detail, SplitPlanResult? plan = null, IReadOnlyList<Guid>? created = null) => new(
            time.GetUtcNow(), topic.Name, action, why, [info.Id], ratios, rates.BytesPerSecond, rates.MessagesPerSecond,
            plan?.Plan?.Points ?? [], plan?.Plan?.Shares ?? [], plan?.HotKeyShare ?? 0, created ?? [], detail);

        var cooldownEnds = CooldownEndsMs(info, settings);
        if (now < cooldownEnds)
            return Decline(handle.Id, Decide(AutoscaleAction.Declined, AutoscaleReason.Cooldown, $"in cooldown for {(cooldownEnds - now) / 1000.0:F0} s more"));

        var bounds = topic.Definition.Bounds;
        var room = bounds.MaxActive - topic.Layout.Active.Count + 1;
        if (room < 2)
            return Decline(handle.Id, Decide(AutoscaleAction.Declined, AutoscaleReason.AtMaxPartitions, $"the topic is at its maximum of {bounds.MaxActive} active partitions"));

        var ways = requestedWays ?? (maxRatio >= settings.MultiWayLoadFactor ? settings.MaxSplitWays : 2);
        ways = Math.Clamp(Math.Min(ways, room), 2, TopicCommands.MaxSplitWays);
        var weightByBytes = reason != AutoscaleReason.LagAboveLimit
            && ratios.GetValueOrDefault(WriteBytesSignal.SignalName) >= ratios.GetValueOrDefault(WriteMessagesSignal.SignalName);
        var plan = SplitPlanner.Plan(info.Range, handle.Load.Samples(), ways, settings, weightByBytes);
        var lagDetail = reason == AutoscaleReason.LagAboveLimit && _signals.OfType<Groups.ConsumerLagSignal>().FirstOrDefault()?.Last(handle.Id) is { } lag
            ? $"{lag}. "
            : "";
        if (plan.Plan is null)
        {
            var why = plan.Declined switch
            {
                SplitDecline.HotKey => AutoscaleReason.HotKey,
                SplitDecline.Unbalanced => AutoscaleReason.Unbalanced,
                _ => AutoscaleReason.NoSplitPoint,
            };
            if (why == AutoscaleReason.HotKey && _lastDecline.GetValueOrDefault(handle.Id, (AutoscaleReason)(-1)) != why)
            {
                HotKeyCounter.Add(1, new KeyValuePair<string, object?>("topic", topic.Name), new KeyValuePair<string, object?>("partition", handle.Id.ToString("D")));
                LogHotKey(logger, topic.Name, handle.Id, plan.HotKeyShare, rates.BytesPerSecond, rates.MessagesPerSecond);
            }

            return Decline(handle.Id, Decide(AutoscaleAction.Declined, why, plan.Detail, plan));
        }

        await using var scope = scopes.CreateAsyncScope();
        scope.ServiceProvider.GetRequiredService<ActorContext>().Set(Actor);
        var result = await scope.ServiceProvider.GetRequiredService<TopicCommands>()
            .HandleAsync(new SplitPartition(topic.Name, handle.Id, plan.Plan.Points), cancellationToken);
        if (result.IsFailure)
            return Decline(handle.Id, Decide(AutoscaleAction.Declined, AutoscaleReason.CommandFailed, $"{result.Error.Code}: {result.Error.Message}", plan));

        _aboveSince.Remove(handle.Id);
        _lastDecline.Remove(handle.Id);
        return Record(Decide(AutoscaleAction.Split, reason, lagDetail + plan.Detail, plan, [.. result.Value.Created.Select(c => c.Id)]));
    }

    private async Task<AutoscaleDecision?> TryMergeAsync(
        TopicLog topic, AutoscaleSettings settings, PartitionHandle left, PartitionHandle right, Dictionary<string, double> combined,
        CancellationToken cancellationToken)
    {
        var now = NowMs();
        var leftRates = left.Load.Rates(now, settings.WindowMs);
        var rightRates = right.Load.Rates(now, settings.WindowMs);
        AutoscaleDecision Decide(AutoscaleAction action, AutoscaleReason why, string detail, IReadOnlyList<Guid>? created = null) => new(
            time.GetUtcNow(), topic.Name, action, why, [left.Id, right.Id], combined,
            leftRates.BytesPerSecond + rightRates.BytesPerSecond, leftRates.MessagesPerSecond + rightRates.MessagesPerSecond,
            [], [], 0, created ?? [], detail);

        foreach (var handle in new[] { left, right })
        {
            var cooldownEnds = CooldownEndsMs(handle.Info, settings);
            if (now < cooldownEnds)
                return DeclineMerge((left.Id, right.Id), Decide(AutoscaleAction.Declined, AutoscaleReason.Cooldown, $"partition {handle.Id} is in cooldown for {(cooldownEnds - now) / 1000.0:F0} s more"));
        }

        var bounds = topic.Definition.Bounds;
        if (topic.Layout.Active.Count - 1 < bounds.MinActive)
            return DeclineMerge((left.Id, right.Id), Decide(AutoscaleAction.Declined, AutoscaleReason.AtMinPartitions, $"the topic is at its minimum of {bounds.MinActive} active partitions"));

        await using var scope = scopes.CreateAsyncScope();
        scope.ServiceProvider.GetRequiredService<ActorContext>().Set(Actor);
        var result = await scope.ServiceProvider.GetRequiredService<TopicCommands>()
            .HandleAsync(new MergePartitions(topic.Name, left.Id, right.Id), cancellationToken);
        if (result.IsFailure)
            return DeclineMerge((left.Id, right.Id), Decide(AutoscaleAction.Declined, AutoscaleReason.CommandFailed, $"{result.Error.Code}: {result.Error.Message}"));

        _belowSince.Remove((left.Id, right.Id));
        _lastMergeDecline.Remove((left.Id, right.Id));
        return Record(Decide(AutoscaleAction.Merge, AutoscaleReason.LoadBelowMergeLimit, "combined load stayed under the merge ratio", [.. result.Value.Created.Select(c => c.Id)]));
    }

    /// <summary>Records a decline when its reason differs from the last one for that partition.</summary>
    private AutoscaleDecision Decline(Guid partitionId, AutoscaleDecision decision)
    {
        if (_lastDecline.TryGetValue(partitionId, out var last) && last == decision.Reason)
            return decision;
        _lastDecline[partitionId] = decision.Reason;
        return Record(decision);
    }

    /// <summary>Records a merge decline when its reason differs from the last one for that pair.</summary>
    private AutoscaleDecision DeclineMerge((Guid Left, Guid Right) pair, AutoscaleDecision decision)
    {
        if (_lastMergeDecline.TryGetValue(pair, out var last) && last == decision.Reason)
            return decision;
        _lastMergeDecline[pair] = decision.Reason;
        return Record(decision);
    }

    private AutoscaleDecision Record(AutoscaleDecision decision)
    {
        _decisions.Enqueue(decision);
        while (_decisions.Count > KeptDecisions)
            _decisions.TryDequeue(out _);
        DecisionCounter.Add(1, new KeyValuePair<string, object?>("action", decision.Action.ToString()), new KeyValuePair<string, object?>("reason", decision.Reason.ToString()));
        LogDecision(
            logger,
            decision.Action,
            decision.Reason,
            decision.Topic,
            string.Join(", ", decision.Partitions),
            decision.MaxLoadRatio,
            string.Join(", ", decision.LoadRatios.Select(kv => string.Create(CultureInfo.InvariantCulture, $"{kv.Key}={kv.Value:F3}"))),
            decision.BytesPerSecond,
            decision.MessagesPerSecond,
            string.Join(", ", decision.SplitPoints.Select(p => p.ToString("X16", CultureInfo.InvariantCulture))),
            string.Join(", ", decision.Shares.Select(s => s.ToString("F3", CultureInfo.InvariantCulture))),
            decision.HotKeyShare,
            string.Join(", ", decision.Created),
            decision.Detail);
        return decision;
    }

    // ---- Pre-splitting hook ----

    public async Task<AutoscaleDecision?> RequestSplitAsync(string topic, Guid partitionId, int ways, string reason, CancellationToken cancellationToken = default)
    {
        ArgumentOutOfRangeException.ThrowIfLessThan(ways, 2);
        var log = await broker.GetTopicAsync(topic, cancellationToken);
        if (log?.Map.Find(partitionId) is not { } handle)
            return null;

        await _evaluating.WaitAsync(cancellationToken);
        try
        {
            var settings = log.Definition.Autoscale ?? AutoscaleSettings.Default;
            var decision = await TrySplitAsync(log, settings, handle, Ratios(log, handle, settings, NowMs()), ways, AutoscaleReason.Requested, cancellationToken);
            LogPreSplitRequest(logger, topic, partitionId, ways, reason);
            return decision;
        }
        finally
        {
            _evaluating.Release();
        }
    }

    public async Task<IReadOnlyList<LoadHistoryPoint>?> GetLoadHistoryAsync(string topic, Guid partitionId, CancellationToken cancellationToken = default)
    {
        var log = await broker.GetTopicAsync(topic, cancellationToken);
        return log?.Handle(partitionId)?.Load.History(NowMs());
    }

    /// <summary>
    /// When a partition's cooldown ends: its creation plus the cooldown, for a partition made by a split or merge. A partition
    /// created with its topic has no cooldown.
    /// </summary>
    public static long CooldownEndsMs(PartitionInfo partition, AutoscaleSettings settings) =>
        partition.Parents.Count == 0 ? long.MinValue : new DateTimeOffset(partition.CreatedAt, TimeSpan.Zero).ToUnixTimeMilliseconds() + settings.CooldownMs;

    private long NowMs() => time.GetUtcNow().ToUnixTimeMilliseconds();

    [LoggerMessage(Level = LogLevel.Information, Message =
        "Autoscale {Action} ({Reason}) on topic {Topic}, partitions [{Partitions}]: load ratio {LoadRatio:F3} ({LoadRatios}), " +
        "{BytesPerSecond:F0} B/s, {MessagesPerSecond:F1} msg/s; split points [{SplitPoints}], shares [{Shares}], hot-key share {HotKeyShare:F3}; " +
        "created [{Created}]. {Detail}")]
    private static partial void LogDecision(
        ILogger logger, AutoscaleAction action, AutoscaleReason reason, string topic, string partitions, double loadRatio, string loadRatios,
        double bytesPerSecond, double messagesPerSecond, string splitPoints, string shares, double hotKeyShare, string created, string detail);

    [LoggerMessage(Level = LogLevel.Warning, Message =
        "Hot key in partition {PartitionId} of topic {Topic}: one key is {HotKeyShare:P1} of the sampled writes ({BytesPerSecond:F0} B/s, {MessagesPerSecond:F1} msg/s). " +
        "The partition is not split, since a split cannot spread one key.")]
    private static partial void LogHotKey(ILogger logger, string topic, Guid partitionId, double hotKeyShare, double bytesPerSecond, double messagesPerSecond);

    [LoggerMessage(Level = LogLevel.Information, Message = "Pre-split of partition {PartitionId} of topic {Topic} into {Ways} requested: {Reason}")]
    private static partial void LogPreSplitRequest(ILogger logger, string topic, Guid partitionId, int ways, string reason);
}

/// <summary>Runs the auto-scaler once a second (by the app's <see cref="TimeProvider"/>).</summary>
internal sealed partial class AutoscalerService(PartitionAutoscaler autoscaler, TimeProvider time, ILogger<AutoscalerService> logger) : BackgroundService
{
    public static readonly TimeSpan Interval = TimeSpan.FromSeconds(1);

    protected override async Task ExecuteAsync(CancellationToken stoppingToken)
    {
        using var timer = new PeriodicTimer(Interval, time);
        try
        {
            while (await timer.WaitForNextTickAsync(stoppingToken))
            {
                try
                {
                    await autoscaler.EvaluateAsync(stoppingToken);
                }
                catch (Exception e) when (e is not OperationCanceledException)
                {
                    LogFailed(logger, e);
                }
            }
        }
        catch (OperationCanceledException)
        {
            // stopping
        }
    }

    [LoggerMessage(Level = LogLevel.Error, Message = "An auto-scaler evaluation failed; the next one runs on the next tick.")]
    private static partial void LogFailed(ILogger logger, Exception exception);
}
