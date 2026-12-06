using System.Diagnostics.Metrics;
using System.Text;
using Crossdock.Messaging.Autoscaling;
using Crossdock.Messaging.Broker;
using Crossdock.Messaging.Storage;
using Crossdock.Messaging.Topics;
using Microsoft.EntityFrameworkCore;
using Microsoft.Extensions.Time.Testing;
using static Crossdock.Messaging.Tests.TopicTestKit;

namespace Crossdock.Messaging.Tests;

/// <summary>
/// The partition auto-scaler, on a FakeTimeProvider: each simulated second publishes that second's records, runs one
/// evaluation, then moves the clock on by a second.
/// </summary>
public sealed class AutoscalerTests : IAsyncLifetime
{
    private readonly FakeTimeProvider _time = new(new DateTimeOffset(2026, 12, 6, 0, 0, 0, TimeSpan.Zero));
    private MessagingTestHost _host = null!;
    private int _second;

    public async Task InitializeAsync() =>
        _host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { Time = _time, BackgroundServices = false });

    public async Task DisposeAsync() => await _host.DisposeAsync();

    private PartitionAutoscaler Autoscaler => _host.Get<PartitionAutoscaler>();

    /// <summary>Settings that only the messages-per-second limit triggers (100 msg/s), with the approved timings.</summary>
    private static AutoscaleSettings Messages100 => AutoscaleSettings.Default with { SplitMessagesPerSecond = 100, SplitBytesPerSecond = 1_000_000_000 };

    private async Task DriveAsync(string topic, int seconds, Func<int, IReadOnlyList<AppendRecord>> perSecond, Action<int>? check = null)
    {
        var broker = _host.Get<MessageBroker>();
        for (var i = 0; i < seconds; i++)
        {
            var records = perSecond(_second);
            if (records.Count > 0)
                Assert.True((await broker.PublishAsync(topic, records)).IsSuccess);
            await Autoscaler.EvaluateAsync();
            check?.Invoke(_second);
            _second++;
            _time.Advance(TimeSpan.FromSeconds(1));
        }
    }

    private static Func<int, IReadOnlyList<AppendRecord>> Uniform(int keys, int perKey = 1) =>
        second => [.. Enumerable.Range(0, keys * perKey).Select(i => Message(i % keys, (second * perKey) + (i / keys)))];

    private IReadOnlyList<AutoscaleDecision> DecisionsFor(string topic) => [.. Autoscaler.Decisions.Where(d => d.Topic == topic)];

    [Fact]
    public async Task A_partition_is_split_after_its_load_stays_above_the_limit_for_60_seconds()
    {
        await _host.CreateTopicAsync("as-split", 1, autoscale: Messages100);
        var topic = await _host.TopicAsync("as-split");

        // 200 msg/s: the 60-second average reaches 100 msg/s at second 29, so the split is due 60 seconds later, at second 89.
        await DriveAsync("as-split", 89, Uniform(200));
        Assert.Single(topic.Layout.Active);
        Assert.Empty(DecisionsFor("as-split"));

        await DriveAsync("as-split", 1, Uniform(200));
        Assert.Equal(2, topic.Layout.Active.Count);
        Assert.True(HashRange.TileTheSpace(topic.Layout.Active.Select(p => p.Range)));
        var decision = Assert.Single(DecisionsFor("as-split"));
        Assert.Equal((AutoscaleAction.Split, AutoscaleReason.LoadAboveLimit), (decision.Action, decision.Reason));
        Assert.Equal(2, decision.Created.Count);
        Assert.InRange(decision.MessagesPerSecond, 199, 201);
        Assert.InRange(decision.LoadRatios[WriteMessagesSignal.SignalName], 1.99, 2.01);
        Assert.All(decision.Shares, s => Assert.InRange(s, 0.3, 0.7));

        // Every acknowledged message is still read in per-key order across the automatic split.
        await DriveAsync("as-split", 5, Uniform(200));
        var records = ReadAtLeast(new TopicReader(topic, HashRange.Full), 95 * 200);
        AssertPerKeyOrder(records, expectedPerKey: 95);
    }

    [Fact]
    public async Task The_split_point_is_the_load_weighted_median_of_the_sampled_key_hashes_not_the_middle_of_the_range()
    {
        // Ten keys sorted by hash; the three lowest carry 3,000-byte values, the rest 100 bytes. By bytes the median is the
        // second key: the split point is just after its hash.
        var keys = Enumerable.Range(0, 10).Select(i => $"median-{i}").OrderBy(k => KeyHash.Of(Encoding.UTF8.GetBytes(k))).ToList();
        var settings = AutoscaleSettings.Default with { SplitBytesPerSecond = 5_000, SplitSustainMs = 0 };
        await _host.CreateTopicAsync("as-median", 1, autoscale: settings);
        var topic = await _host.TopicAsync("as-median");

        await DriveAsync("as-median", 40, _ => [.. keys.Select((k, i) => new AppendRecord(Encoding.UTF8.GetBytes(k), new byte[i < 3 ? 3000 : 100]))]);

        var decision = Assert.Single(DecisionsFor("as-median"), d => d.Action == AutoscaleAction.Split);
        var expected = KeyHash.Of(Encoding.UTF8.GetBytes(keys[1])) + 1;
        Assert.Equal([expected], decision.SplitPoints);
        Assert.NotEqual(HashRange.Full.EqualSplitPoints(2), decision.SplitPoints);
        Assert.Equal(expected, topic.Layout.Active[1].Range.Start);
        Assert.InRange(decision.Shares[0], 0.6, 0.63);
    }

    [Fact]
    public async Task A_hot_key_blocks_the_split_and_emits_a_metric_and_a_decision_instead()
    {
        long hotKeyMetric = 0;
        using var listener = new MeterListener();
        listener.InstrumentPublished = (instrument, l) =>
        {
            if (instrument.Meter.Name == PartitionAutoscaler.MeterName && instrument.Name == "crossdock.messaging.autoscale.hot_keys")
                l.EnableMeasurementEvents(instrument);
        };
        listener.SetMeasurementEventCallback<long>((_, value, tags, _) =>
        {
            foreach (var tag in tags)
            {
                if (tag is { Key: "topic", Value: "as-hot-key" })
                    Interlocked.Add(ref hotKeyMetric, value);
            }
        });
        listener.Start();

        await _host.CreateTopicAsync("as-hot-key", 1, autoscale: Messages100 with { SplitSustainMs = 0 });
        var topic = await _host.TopicAsync("as-hot-key");

        // 100 records a second for one key, one each for 99 others: the hot key is half the samples.
        await DriveAsync("as-hot-key", 60, second => [.. Enumerable.Range(0, 100).Select(i => Message(1000, (second * 100) + i)), .. Enumerable.Range(0, 99).Select(k => Message(k, second))]);

        Assert.Single(topic.Layout.Active);
        var decision = Assert.Single(DecisionsFor("as-hot-key"));
        Assert.Equal((AutoscaleAction.Declined, AutoscaleReason.HotKey), (decision.Action, decision.Reason));
        Assert.InRange(decision.HotKeyShare, 0.45, 0.55);
        Assert.Equal(1, Interlocked.Read(ref hotKeyMetric));
    }

    [Fact]
    public async Task A_split_is_declined_when_a_side_would_get_less_than_30_percent_of_the_sampled_load()
    {
        // Five keys, none hot by count (20% each), but one carries almost all the bytes: no split point balances the load.
        var settings = AutoscaleSettings.Default with { SplitBytesPerSecond = 5_000, SplitSustainMs = 0 };
        await _host.CreateTopicAsync("as-balance", 1, autoscale: settings);
        var topic = await _host.TopicAsync("as-balance");

        await DriveAsync("as-balance", 60, _ => [.. Enumerable.Range(0, 5).Select(k => new AppendRecord(Encoding.UTF8.GetBytes($"b-{k}"), new byte[k == 0 ? 10_000 : 100]))]);

        Assert.Single(topic.Layout.Active);
        var decision = Assert.Single(DecisionsFor("as-balance"));
        Assert.Equal((AutoscaleAction.Declined, AutoscaleReason.Unbalanced), (decision.Action, decision.Reason));
        Assert.Contains("each needs 30.0%", decision.Detail);
    }

    [Fact]
    public async Task At_four_times_the_limit_a_partition_is_split_four_ways_at_weighted_quantiles()
    {
        await _host.CreateTopicAsync("as-nway", 1, autoscale: Messages100);
        var topic = await _host.TopicAsync("as-nway");

        // 500 msg/s over 500 keys: above the limit from second 11; split at second 71, when the load is 5 times the limit.
        await DriveAsync("as-nway", 72, Uniform(500));

        var decision = Assert.Single(DecisionsFor("as-nway"));
        Assert.Equal(AutoscaleAction.Split, decision.Action);
        Assert.True(decision.MaxLoadRatio >= 4);
        Assert.Equal(4, decision.Created.Count);
        Assert.Equal(3, decision.SplitPoints.Count);
        Assert.All(decision.Shares, s => Assert.InRange(s, 0.2, 0.3));
        Assert.Equal(4, topic.Layout.Active.Count);
        Assert.True(HashRange.TileTheSpace(topic.Layout.Active.Select(p => p.Range)));
    }

    [Fact]
    public async Task Two_adjacent_partitions_merge_after_their_combined_load_stays_under_25_percent_for_10_minutes()
    {
        await _host.CreateTopicAsync("as-merge", 2, autoscale: AutoscaleSettings.Default);
        var topic = await _host.TopicAsync("as-merge");

        await DriveAsync("as-merge", 600, Uniform(2));
        Assert.Equal(2, topic.Layout.Active.Count);

        await DriveAsync("as-merge", 1, Uniform(2));
        var only = Assert.Single(topic.Layout.Active);
        Assert.Equal(HashRange.Full, only.Range);
        var decision = Assert.Single(DecisionsFor("as-merge"));
        Assert.Equal((AutoscaleAction.Merge, AutoscaleReason.LoadBelowMergeLimit), (decision.Action, decision.Reason));
        Assert.True(decision.MaxLoadRatio < 0.25);
    }

    [Fact]
    public async Task A_partition_made_by_a_split_is_not_merged_during_its_5_minute_cooldown()
    {
        await _host.CreateTopicAsync("as-cooldown", 1, autoscale: AutoscaleSettings.Default with { MergeSustainMs = 60_000 });
        var topic = await _host.TopicAsync("as-cooldown");
        var split = await _host.SplitAsync("as-cooldown", topic.Layout.Active.Single().Id);
        Assert.True(split.IsSuccess);

        // The merge would be due after 60 s of low load, but the children are in their cooldown until 300 s.
        await DriveAsync("as-cooldown", 300, Uniform(2));
        Assert.Equal(2, topic.Layout.Active.Count);
        var declined = Assert.Single(DecisionsFor("as-cooldown"));
        Assert.Equal((AutoscaleAction.Declined, AutoscaleReason.Cooldown), (declined.Action, declined.Reason));
        Assert.Equal(_time.GetUtcNow() - TimeSpan.FromSeconds(240), declined.At);

        await DriveAsync("as-cooldown", 1, Uniform(2));
        Assert.Single(topic.Layout.Active);
        Assert.Equal(AutoscaleAction.Merge, DecisionsFor("as-cooldown")[^1].Action);
    }

    [Fact]
    public async Task Auto_scaling_is_off_by_default()
    {
        await using (var scope = _host.Scope(Actor))
            Assert.Null((await scope.Get<TopicCommands>().HandleAsync(new CreateTopic("as-off", SmallSegments(1024 * 1024)))).Value.Autoscale);
        var topic = await _host.TopicAsync("as-off");

        // 1,500 msg/s for 150 s: well above the default limit of 1,000 msg/s, but nothing happens.
        await DriveAsync("as-off", 150, Uniform(1500));

        Assert.Single(topic.Layout.Active);
        Assert.Empty(DecisionsFor("as-off"));
        await using var read = _host.Scope();
        Assert.Empty(await read.Db().TopicAutoscales.ToListAsync());
    }

    [Fact]
    public async Task The_auto_scaler_never_goes_outside_the_topic_bounds()
    {
        await _host.CreateTopicAsync("as-max", 1, bounds: new PartitionBounds(1, 2), autoscale: Messages100 with { CooldownMs = 0 });
        var topic = await _host.TopicAsync("as-max");

        // 500 msg/s would split 4 ways, and the children would split again; the maximum of 2 caps both.
        await DriveAsync("as-max", 200, Uniform(500), _ => Assert.InRange(topic.Layout.Active.Count, 1, 2));
        Assert.Equal(2, topic.Layout.Active.Count);
        Assert.Equal(2, Assert.Single(DecisionsFor("as-max"), d => d.Action == AutoscaleAction.Split).Created.Count);
        Assert.Contains(DecisionsFor("as-max"), d => d.Reason == AutoscaleReason.AtMaxPartitions);

        await _host.CreateTopicAsync("as-min", 2, bounds: new PartitionBounds(2, 8), autoscale: AutoscaleSettings.Default with { MergeSustainMs = 0 });
        await DriveAsync("as-min", 5, Uniform(2));
        Assert.Equal(2, (await _host.TopicAsync("as-min")).Layout.Active.Count);
        Assert.Equal(AutoscaleReason.AtMinPartitions, Assert.Single(DecisionsFor("as-min")).Reason);
    }

    [Fact]
    public async Task The_pre_split_hook_splits_ahead_of_time_and_exposes_the_load_history()
    {
        await _host.CreateTopicAsync("as-pre", 1, autoscale: AutoscaleSettings.Default);
        var topic = await _host.TopicAsync("as-pre");
        await DriveAsync("as-pre", 30, Uniform(10));
        var partition = topic.Layout.Active.Single();
        var hook = _host.Get<IPartitionPreSplitter>();

        var history = await hook.GetLoadHistoryAsync("as-pre", partition.Id);
        Assert.Equal(PartitionLoad.HistorySeconds, history!.Count);
        Assert.Equal(300, history.Sum(p => p.Messages));
        Assert.Equal(10, history[^2].Messages);
        Assert.Equal(_time.GetUtcNow().ToUnixTimeSeconds(), history[^1].UnixSecond);

        var decision = await hook.RequestSplitAsync("as-pre", partition.Id, 3, "forecast: Monday morning orders");
        Assert.Equal((AutoscaleAction.Split, AutoscaleReason.Requested), (decision!.Action, decision.Reason));
        Assert.Equal(3, topic.Layout.Active.Count);
        Assert.Null(await hook.RequestSplitAsync("as-pre", partition.Id, 2, "already sealed"));
        Assert.Null(await hook.GetLoadHistoryAsync("missing", partition.Id));
    }
}
