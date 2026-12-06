using System.Globalization;
using System.Text;
using Crossdock.Messaging.Autoscaling;
using Crossdock.Messaging.Broker;
using Crossdock.Messaging.Storage;
using Crossdock.Messaging.Topics;
using static Crossdock.Messaging.Demo.Narrator;

namespace Crossdock.Messaging.Demo.Scenarios;

/// <summary>What the auto-scaler scenario found. Times are simulated seconds since the scenario's clock started.</summary>
internal sealed record AutoscaleOutcome(
    int AboveSinceSecond,
    int SplitAtSecond,
    ulong SplitPoint,
    IReadOnlyList<double> SplitShares,
    bool CooldownDeclined,
    double CooldownRemainingSeconds,
    int ResplitAtSecond,
    int OrdersActiveAfterCooldown,
    bool HotKeyDeclined,
    double HotKeyShare,
    int EventsActive,
    int NWays,
    double NWayLoadRatio,
    int AuditDecisions,
    int AuditActive,
    double AuditLoadRatio,
    int Merges,
    int MergeAtSecond,
    int ReturnsActive,
    int Decisions);

/// <summary>A simulated clock: it moves only when the scenario advances it, one second at a time.</summary>
internal sealed class DemoClock(DateTimeOffset start) : TimeProvider
{
    private long _ticks = start.UtcTicks;

    public DateTimeOffset Start { get; } = start;

    public override DateTimeOffset GetUtcNow() => new(Interlocked.Read(ref _ticks), TimeSpan.Zero);

    public void Advance(TimeSpan by) => Interlocked.Add(ref _ticks, by.Ticks);

    public int Seconds(DateTimeOffset at) => (int)Math.Round((at - Start).TotalSeconds);
}

/// <summary>
/// Keyed traffic over key-0000 to key-0999: each key weighted by where its xxHash64 falls, optionally plus one hot key with
/// a fixed share of the messages. Seeded, so every run sends the same keys in the same order.
/// </summary>
internal sealed class KeyedTraffic
{
    private static readonly byte[] Value = "v"u8.ToArray();
    private readonly byte[][] _keys;
    private readonly double[] _cumulative;
    private readonly byte[] _hotKey = "key-HOT"u8.ToArray();
    private readonly double _hotShare;
    private readonly Random _random;

    public KeyedTraffic(Func<ulong, double> weight, double hotShare = 0, int seed = 157)
    {
        _keys = [.. Enumerable.Range(0, 1000).Select(k => Encoding.UTF8.GetBytes(DemoMessages.Key(k)))];
        _cumulative = new double[_keys.Length];
        double total = 0;
        for (var i = 0; i < _keys.Length; i++)
            _cumulative[i] = total += weight(KeyHash.Of(_keys[i]));
        _hotShare = hotShare;
        _random = new Random(seed);
    }

    public List<AppendRecord> Next(int count)
    {
        var records = new List<AppendRecord>(count);
        for (var i = 0; i < count; i++)
        {
            if (_hotShare > 0 && _random.NextDouble() < _hotShare)
            {
                records.Add(new AppendRecord(_hotKey, Value));
                continue;
            }

            var index = Array.BinarySearch(_cumulative, _random.NextDouble() * _cumulative[^1]);
            records.Add(new AppendRecord(_keys[index < 0 ? ~index : index], Value));
        }

        return records;
    }
}

/// <summary>
/// The partition auto-scaler at work on a simulated clock, with the approved default settings (60 s window, 1,000 msg/s or
/// 1 MiB/s for 60 s, 25% hot-key guard, 30% balance check, N-way at 4x, merge under 25% for 10 minutes, 5-minute cooldown).
/// Each simulated second the scenario publishes that second's traffic, moves the clock one second and runs one evaluation,
/// as the app's once-a-second timer would. Every decision is printed from the auto-scaler's decision log with its numbers.
/// </summary>
internal sealed class AutoscaleScenario(Narrator narrator, string directory)
{
    private static readonly DateTimeOffset ClockStart = new(2026, 12, 6, 9, 0, 0, TimeSpan.Zero);
    private readonly DemoClock _clock = new(ClockStart);
    private readonly AutoscaleSettings _settings = AutoscaleSettings.Default;
    private readonly Dictionary<string, PartitionView> _views = [];
    private readonly Dictionary<Guid, long> _aboveSince = [];
    private readonly Dictionary<(Guid, Guid), long> _belowSince = [];
    private DemoBroker _demo = null!;
    private PartitionAutoscaler _autoscaler = null!;
    private int _seen;

    /// <summary>Pause per simulated second, in milliseconds at pace 1 (so the recording shows the clock moving).</summary>
    public int MillisecondsPerSecond { get; init; } = 12;

    public async Task<AutoscaleOutcome> RunAsync()
    {
        var n = narrator;
        n.Title("Partition auto-scaler: decisions on a simulated clock");
        await using var demo = _demo = await DemoBroker.StartAsync(directory, _clock);
        _autoscaler = demo.Get<PartitionAutoscaler>();
        n.Say($"Defaults: split at {N(_settings.SplitMessagesPerSecond)} msg/s or {N(_settings.SplitBytesPerSecond)} B/s, as a {_settings.WindowMs / 1000} s moving average, held for {_settings.SplitSustainMs / 1000} s;");
        n.Say($"hot-key guard {Crossdock.Messaging.Autoscaling.Percent.Format(_settings.HotKeyRatio, 0)}, balance check {Crossdock.Messaging.Autoscaling.Percent.Format(_settings.MinSideRatio, 0)} a side, N-way at {_settings.MultiWayLoadFactor}x, merge under {Crossdock.Messaging.Autoscaling.Percent.Format(_settings.MergeLoadRatio, 0)} for {_settings.MergeSustainMs / 60_000} min, cooldown {_settings.CooldownMs / 60_000} min.");
        n.Say($"The clock is simulated: each step publishes one second of traffic, moves the clock 1 s and runs one evaluation.");

        // (a) Sustained load: split at the load-weighted median.
        n.Step("\"orders\": 1,500 msg/s, keys in the lowest quarter of the hash space 3x as busy");
        var orders = await CreateAsync("orders", 1, autoscale: true);
        var skewed = new KeyedTraffic(hash => hash < 0x4000_0000_0000_0000UL ? 3 : 1);
        var split = await DriveUntilAsync([(orders, () => skewed.Next(1500))], d => d is { Topic: "orders", Action: AutoscaleAction.Split }, 300);
        var aboveSince = _clock.Seconds(DateTimeOffset.FromUnixTimeMilliseconds(_aboveSinceAtDecision[split.Partitions[0]]));
        n.Good($"Split at {n.Bold(PartitionView.Hex(split.SplitPoints[0]))}, the load-weighted median, not the middle of the range ({PartitionView.Hex(HashRange.Full.Divide(2)[1].Start)}): each side gets half the load.");

        // (e) Cooldown: the children are hot at once, but were just made.
        n.Step("\"orders\": load doubles to 3,000 msg/s, so both new partitions are over the limit at once");
        var cooldown = await DriveUntilAsync([(orders, () => skewed.Next(3000))], d => d is { Topic: "orders", Reason: AutoscaleReason.Cooldown }, 300);
        var cooldownRemaining = double.Parse(cooldown.Detail.Split(' ')[3], CultureInfo.InvariantCulture);
        n.Good($"Re-split declined: the partitions are in their {_settings.CooldownMs / 60_000}-minute cooldown. Load stays at 3,000 msg/s until it ends...");
        await DriveUntilAsync([(orders, () => skewed.Next(3000))], _ => orders.Layout.Active.Count >= 4, 400);
        var resplit = _autoscaler.Decisions.Last(d => d is { Topic: "orders", Action: AutoscaleAction.Split });
        n.Good($"Cooldown over: both split again. \"orders\" has {orders.Layout.Active.Count} active partitions.");
        await TurnOffAsync("orders");

        // (b) Hot key: declined.
        n.Step("\"events\": 1,500 msg/s, 30% of them for one key (key-HOT)");
        var events = await CreateAsync("events", 1, autoscale: true);
        var hot = new KeyedTraffic(_ => 1, hotShare: 0.30, seed: 7);
        var hotKey = await DriveUntilAsync([(events, () => hot.Next(1500))], d => d is { Topic: "events", Reason: AutoscaleReason.HotKey }, 300);
        await DriveUntilAsync([(events, () => hot.Next(1500))], _ => false, 30);
        n.Good($"No split: one key is {Crossdock.Messaging.Autoscaling.Percent.Format(hotKey.HotKeyShare, 1)} of the samples (guard {Crossdock.Messaging.Autoscaling.Percent.Format(_settings.HotKeyRatio, 0)}); a split cannot spread one key. 30 s later: still {events.Layout.Active.Count} partition, no repeat entry.");
        await TurnOffAsync("events");

        // (c) N-way split, and (f) the same load with auto-scaling off.
        n.Step("\"clicks\" (auto-scaling on) and \"audit\" (auto-scaling off): 5,000 msg/s each, 5x the limit");
        var clicks = await CreateAsync("clicks", 1, autoscale: true);
        var audit = await CreateAsync("audit", 1, autoscale: false);
        var uniformA = new KeyedTraffic(_ => 1, seed: 11);
        var uniformB = new KeyedTraffic(_ => 1, seed: 13);
        var nWay = await DriveUntilAsync(
            [(clicks, () => uniformA.Next(5000)), (audit, () => uniformB.Next(5000))], d => d is { Topic: "clicks", Action: AutoscaleAction.Split }, 300);
        var auditRates = audit.Map.Active[0].Load.Rates(_clock.GetUtcNow().ToUnixTimeMilliseconds(), _settings.WindowMs);
        var auditRatio = auditRates.MessagesPerSecond / _settings.SplitMessagesPerSecond;
        var auditDecisions = _autoscaler.Decisions.Count(d => d.Topic == "audit");
        n.Good($"\"clicks\" split {nWay.SplitPoints.Count + 1} ways in one step: its load was {nWay.MaxLoadRatio:F2}x the limit (N-way from {_settings.MultiWayLoadFactor}x).");
        n.Good($"\"audit\", auto-scaling off: {auditRates.MessagesPerSecond:N1} msg/s = {auditRatio:F2}x the limit for {_clock.Seconds(_clock.GetUtcNow()) - _clock.Seconds(_topicCreated["audit"])} s, " +
               $"{n.Bold(N(auditDecisions))} decisions, still {n.Bold(N(audit.Layout.Active.Count))} partition.");
        await TurnOffAsync("clicks");

        // (d) Quiet neighbours merge after 10 minutes.
        n.Step("\"returns\": 4 partitions sharing 40 msg/s, far under 25% of the limit");
        var returns = await CreateAsync("returns", 4, autoscale: true);
        var quiet = new KeyedTraffic(_ => 1, seed: 17);
        await DriveUntilAsync([(returns, () => quiet.Next(40))], _ => returns.Layout.Active.Count <= 2, 700, pace: 0.25);
        var merges = _autoscaler.Decisions.Where(d => d is { Topic: "returns", Action: AutoscaleAction.Merge }).ToList();
        n.Good($"After {_settings.MergeSustainMs / 60_000} minutes under {Crossdock.Messaging.Autoscaling.Percent.Format(_settings.MergeLoadRatio, 0)}, adjacent pairs merged: {returns.Layout.Active.Count} active partitions.");

        n.Step("The decision log");
        n.Say("Every decision is written through ILogger with these numbers, kept in memory (the last 1,000) and counted by the");
        n.Say("crossdock.messaging.autoscale.decisions metric. In order:");
        var decisions = _autoscaler.Decisions;
        foreach (var d in decisions)
        {
            n.Data($"{Stamp(d.At)}  {d.Topic,-8} {Action(d),-9} {d.Reason,-20} {d.MessagesPerSecond,9:N1} msg/s  ratio {d.MaxLoadRatio:F2}  {Names(d)}{Points(d)}");
        }

        n.Pause(1500);
        return new AutoscaleOutcome(
            aboveSince, _clock.Seconds(split.At), split.SplitPoints[0], split.Shares,
            true, cooldownRemaining, _clock.Seconds(resplit.At), orders.Layout.Active.Count,
            true, hotKey.HotKeyShare, events.Layout.Active.Count,
            nWay.SplitPoints.Count + 1, nWay.MaxLoadRatio,
            auditDecisions, audit.Layout.Active.Count, auditRatio,
            merges.Count, merges.Count == 0 ? -1 : _clock.Seconds(merges[0].At), returns.Layout.Active.Count,
            decisions.Count);
    }

    private readonly Dictionary<string, DateTimeOffset> _topicCreated = [];
    private readonly Dictionary<Guid, long> _aboveSinceAtDecision = [];

    private async Task<TopicLog> CreateAsync(string name, int partitions, bool autoscale)
    {
        var topic = await _demo.CreateTopicAsync(name, partitions, segmentBytes: 4 * 1024 * 1024, autoscale: autoscale ? _settings : null);
        _views[name] = new PartitionView(narrator, topic);
        _topicCreated[name] = _clock.GetUtcNow();
        narrator.Say($"Created \"{name}\" with {partitions} partition{(partitions == 1 ? "" : "s")}, auto-scaling {(autoscale ? "on" : "off")}.");
        return topic;
    }

    private async Task TurnOffAsync(string name)
    {
        var result = await _demo.CommandAsync(c => c.HandleAsync(new ChangeTopic(name, Autoscale: new AutoscaleChange.TurnOff())));
        if (result.IsFailure)
            throw new InvalidOperationException(result.Error.Message);
        narrator.Say(narrator.Dim($"Auto-scaling turned off for \"{name}\", so it stays as it is while the demo goes on."));
    }

    /// <summary>
    /// Runs simulated seconds until a decision matches <paramref name="until"/> (returned) or <paramref name="maxSeconds"/>
    /// pass. Each second: publish, move the clock, track when each partition went over (and each pair under) its limit,
    /// evaluate, print new decisions.
    /// </summary>
    private async Task<AutoscaleDecision> DriveUntilAsync(
        IReadOnlyList<(TopicLog Topic, Func<List<AppendRecord>> Load)> traffic, Func<AutoscaleDecision, bool> until, int maxSeconds, double pace = 1)
    {
        AutoscaleDecision? found = null;
        for (var second = 0; second < maxSeconds && found is null; second++)
        {
            foreach (var (topic, load) in traffic)
            {
                var published = await _demo.Broker.PublishAsync(topic.Name, load());
                if (published.IsFailure)
                    throw new InvalidOperationException(published.Error.Message);
            }

            _clock.Advance(TimeSpan.FromSeconds(1));
            Track();
            await _autoscaler.EvaluateAsync();
            var decisions = _autoscaler.Decisions;
            foreach (var decision in decisions.Skip(_seen))
            {
                Print(decision);
                if (found is null && until(decision))
                    found = decision;
            }

            _seen = decisions.Count;
            narrator.Progress(ProgressLine(traffic.Select(t => t.Topic)));
            narrator.Pause((int)(MillisecondsPerSecond * pace));
        }

        narrator.ClearProgress();
        return found ?? Dummy;
    }

    private static readonly AutoscaleDecision Dummy = new(
        DateTimeOffset.MinValue, "", AutoscaleAction.Declined, AutoscaleReason.NoSplitPoint, [Guid.Empty], new Dictionary<string, double>(), 0, 0, [], [], 0, [], "");

    private long NowMs => _clock.GetUtcNow().ToUnixTimeMilliseconds();

    /// <summary>Notes when each active partition went over the limit, and each adjacent pair under the merge ratio (as the auto-scaler does).</summary>
    private void Track()
    {
        foreach (var topic in _demo.Broker.OpenTopics)
        {
            if (topic.Definition.Autoscale is null)
                continue;
            var active = topic.Map.Active;
            var ratios = active.Select(h => Ratio(h)).ToList();
            for (var i = 0; i < active.Count; i++)
            {
                if (ratios[i] >= 1)
                    _aboveSince.TryAdd(active[i].Id, NowMs);
                else
                    _aboveSince.Remove(active[i].Id);
                if (i + 1 < active.Count)
                {
                    var key = (active[i].Id, active[i + 1].Id);
                    if (CombinedRatio(active[i], active[i + 1]) < _settings.MergeLoadRatio)
                        _belowSince.TryAdd(key, NowMs);
                    else
                        _belowSince.Remove(key);
                }
            }
        }
    }

    private double Ratio(PartitionHandle handle)
    {
        var rates = handle.Load.Rates(NowMs, _settings.WindowMs);
        return Math.Max(rates.MessagesPerSecond / _settings.SplitMessagesPerSecond, rates.BytesPerSecond / _settings.SplitBytesPerSecond);
    }

    private double CombinedRatio(PartitionHandle left, PartitionHandle right)
    {
        var a = left.Load.Rates(NowMs, _settings.WindowMs);
        var b = right.Load.Rates(NowMs, _settings.WindowMs);
        return Math.Max((a.MessagesPerSecond + b.MessagesPerSecond) / _settings.SplitMessagesPerSecond, (a.BytesPerSecond + b.BytesPerSecond) / _settings.SplitBytesPerSecond);
    }

    private string ProgressLine(IEnumerable<TopicLog> topics)
    {
        var parts = topics.Select(t =>
        {
            var rates = t.Map.Active.Select(h => h.Load.Rates(NowMs, _settings.WindowMs).MessagesPerSecond).ToList();
            var shown = string.Join(" ", rates.Take(4).Select(r => r.ToString("N0", CultureInfo.InvariantCulture)));
            return $"{t.Name}: {t.Map.Active.Count} active, msg/s (60 s avg) {shown}{(rates.Count > 4 ? " ..." : "")}";
        });
        return $"{Stamp(_clock.GetUtcNow())}  {string.Join("   ", parts)}";
    }

    private string Stamp(DateTimeOffset at)
    {
        var seconds = _clock.Seconds(at);
        return $"t+{seconds / 60:D2}:{seconds % 60:D2}";
    }

    private string StampMs(long ms) => Stamp(DateTimeOffset.FromUnixTimeMilliseconds(ms));

    private static string Action(AutoscaleDecision d) => d.Action switch
    {
        AutoscaleAction.Split => "SPLIT",
        AutoscaleAction.Merge => "MERGE",
        _ => "DECLINED",
    };

    /// <summary>The split points, against the middle of the parent's range, or the hot-key share of a hot-key decline.</summary>
    private string Points(AutoscaleDecision d)
    {
        if (d.Reason == AutoscaleReason.HotKey)
            return $"  hot key {(d.HotKeyShare * 100).ToString("F1", CultureInfo.InvariantCulture)}% of samples";
        if (d.SplitPoints.Count == 0)
            return "";
        var range = _demo.Broker.TryGetOpen(d.Topic)!.Layout.Find(d.Partitions[0])!.Range;
        return $"  at {string.Join(", ", d.SplitPoints.Select(PartitionView.Hex))} (range middle {PartitionView.Hex(range.Divide(2)[1].Start)})";
    }

    private string Names(AutoscaleDecision d)
    {
        var view = _views[d.Topic];
        var from = string.Join(" + ", d.Partitions.Select(view.Name));
        return d.Created.Count == 0 ? from : $"{from} -> {string.Join(", ", d.Created.Select(view.Name))}";
    }

    private string Described(PartitionView view, TopicLog topic, Guid id) => $"{view.Name(id)} [{PartitionView.Range(topic.Layout.Find(id)!.Range)}]";

    /// <summary>One decision from the log, with the measured rates, the thresholds and why.</summary>
    private void Print(AutoscaleDecision d)
    {
        var n = narrator;
        n.ClearProgress();
        var view = _views[d.Topic];
        var topic = _demo.Broker.TryGetOpen(d.Topic)!;
        var messagesRatio = d.LoadRatios.GetValueOrDefault(WriteMessagesSignal.SignalName);
        var bytesRatio = d.LoadRatios.GetValueOrDefault(WriteBytesSignal.SignalName);
        var label = d.Action switch
        {
            AutoscaleAction.Split => n.Paint("1;30;42", " SPLIT "),
            AutoscaleAction.Merge => n.Paint("1;30;46", " MERGE "),
            _ => n.Paint("1;30;43", " DECLINED "),
        };
        var subject = string.Join(" + ", d.Partitions.Select(id => Described(view, topic, id)));
        var created = d.Created.Count == 0 ? "" : " -> " + string.Join(", ", d.Created.Select(id => Described(view, topic, id)));
        n.Output.WriteLine($"  {n.Bold(Stamp(d.At))}  {label} {n.Dim(d.Reason.ToString())}  \"{d.Topic}\" {subject}{created}");

        var indent = new string(' ', 12);
        if (d.Action == AutoscaleAction.Merge)
        {
            var since = _belowSince.GetValueOrDefault((d.Partitions[0], d.Partitions[1]), NowMs);
            n.Output.WriteLine($"{indent}combined {d.MessagesPerSecond:N1} msg/s (ratio {messagesRatio:F3}), {d.BytesPerSecond:N0} B/s (ratio {bytesRatio:F4})");
            n.Output.WriteLine($"{indent}under {Crossdock.Messaging.Autoscaling.Percent.Format(_settings.MergeLoadRatio, 0)} of the limit ({_settings.MergeLoadRatio * _settings.SplitMessagesPerSecond:N0} msg/s, {_settings.MergeLoadRatio * _settings.SplitBytesPerSecond:N0} B/s) since {StampMs(since)}: {(NowMs - since) / 1000} s >= {_settings.MergeSustainMs / 1000} s");
        }
        else
        {
            var since = _aboveSince.GetValueOrDefault(d.Partitions[0], NowMs);
            _aboveSinceAtDecision[d.Partitions[0]] = since;
            n.Output.WriteLine($"{indent}{d.MessagesPerSecond:N1} msg/s vs limit {N(_settings.SplitMessagesPerSecond)} (ratio {messagesRatio:F2}), {d.BytesPerSecond:N0} B/s vs limit {N(_settings.SplitBytesPerSecond)} (ratio {bytesRatio:F3})");
            n.Output.WriteLine($"{indent}at or over the limit since {StampMs(since)}: {(NowMs - since) / 1000} s >= {_settings.SplitSustainMs / 1000} s");
            switch (d.Reason)
            {
                case AutoscaleReason.LoadAboveLimit or AutoscaleReason.Requested when d.Action == AutoscaleAction.Split:
                    var range = topic.Layout.Find(d.Partitions[0])!.Range;
                    var middle = range.Divide(2)[1].Start;
                    var points = string.Join(", ", d.SplitPoints.Select(PartitionView.Hex));
                    var shares = string.Join(" / ", d.Shares.Select(s => (s * 100).ToString("F1", CultureInfo.InvariantCulture) + "%"));
                    var ways = d.SplitPoints.Count + 1;
                    n.Output.WriteLine(ways == 2
                        ? $"{indent}split point {n.Bold(points)} = load-weighted median of the sampled keys; range middle {PartitionView.Hex(middle)}; load shares {shares} (each >= {Crossdock.Messaging.Autoscaling.Percent.Format(_settings.MinSideRatio, 0)})"
                        : $"{indent}{n.Bold($"{ways}-way")}: ratio {d.MaxLoadRatio:F2} >= {_settings.MultiWayLoadFactor:F1}x; split points {n.Bold(points)} at weighted quantiles; load shares {shares}");
                    n.Output.WriteLine($"{indent}{n.Dim(d.Detail)}");
                    break;
                case AutoscaleReason.HotKey:
                    n.Output.WriteLine($"{indent}{n.Yellow($"hot key: {d.Detail}")}, guard {Crossdock.Messaging.Autoscaling.Percent.Format(_settings.HotKeyRatio, 0)}: a split cannot spread one key (hot_keys metric + warning)");
                    break;
                case AutoscaleReason.Cooldown:
                    var made = new DateTimeOffset(topic.Layout.Find(d.Partitions[0])!.CreatedAt, TimeSpan.Zero);
                    n.Output.WriteLine($"{indent}{n.Yellow($"cooldown: {d.Detail}")}; made at {Stamp(made)}, cooldown {_settings.CooldownMs / 1000} s after a split or merge");
                    break;
                default:
                    n.Output.WriteLine($"{indent}{d.Detail}");
                    break;
            }
        }

        n.Output.Flush();
        n.Pause(700);
    }
}
