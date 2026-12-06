using Crossdock.Messaging.Autoscaling;
using Crossdock.Messaging.Topics;

namespace Crossdock.Messaging.Tests;

public class SplitPlannerTests
{
    private static readonly AutoscaleSettings Settings = AutoscaleSettings.Default;

    [Fact]
    public void Two_ways_split_just_after_the_weighted_median_hash()
    {
        // Weights 1, 1, 6, 1, 1 (by count, each hash sampled that many times): the median is the third hash.
        var samples = new[] { (100UL, 1), (200UL, 1), (300UL, 6), (400UL, 1), (500UL, 1) }
            .SelectMany(s => Enumerable.Repeat(new KeySample(s.Item1, 10), s.Item2)).ToList();
        var relaxed = Settings with { HotKeyRatio = 1, MinSideRatio = 0.1 };

        var result = SplitPlanner.Plan(new HashRange(0, 1000), samples, 2, relaxed, weightByBytes: false);

        Assert.Equal([301UL], result.Plan!.Points);
        Assert.Equal([0.8, 0.2], result.Plan.Shares.Select(s => Math.Round(s, 6)));
    }

    [Fact]
    public void Weighting_by_bytes_moves_the_split_point_to_where_the_bytes_are()
    {
        var samples = new List<KeySample> { new(10, 300), new(20, 300), new(30, 10), new(40, 10), new(50, 300) };

        Assert.Equal([31UL], SplitPlanner.Plan(new HashRange(0, 100), samples, 2, Settings, weightByBytes: false).Plan!.Points);
        var byBytes = SplitPlanner.Plan(new HashRange(0, 100), samples, 2, Settings, weightByBytes: true).Plan!;
        Assert.Equal([21UL], byBytes.Points);
        Assert.Equal(600.0 / 920, byBytes.Shares[0], 6);
    }

    [Fact]
    public void Four_ways_split_at_the_weighted_quartiles()
    {
        var samples = Enumerable.Range(1, 400).Select(i => new KeySample((ulong)i * 10, 1)).ToList();

        var result = SplitPlanner.Plan(new HashRange(0, 10_000), samples, 4, Settings, weightByBytes: false);

        Assert.Equal([1001UL, 2001UL, 3001UL], result.Plan!.Points);
        Assert.All(result.Plan.Shares, s => Assert.Equal(0.25, s, 6));
    }

    [Fact]
    public void An_unbalanced_four_way_split_falls_back_to_fewer_ways()
    {
        // Three keys of equal weight: four children cannot each get 15%, three can.
        var samples = new List<KeySample> { new(10, 1), new(20, 1), new(30, 1), new(10, 1), new(20, 1), new(30, 1) };
        var result = SplitPlanner.Plan(new HashRange(0, 100), samples, 4, Settings with { HotKeyRatio = 0.5 }, weightByBytes: false);

        Assert.Equal(3, result.Ways);
        Assert.Equal([11UL, 21UL], result.Plan!.Points);
    }

    [Fact]
    public void A_key_with_a_quarter_of_the_samples_is_hot()
    {
        var samples = Enumerable.Range(0, 75).Select(i => new KeySample((ulong)i, 1)).Concat(Enumerable.Repeat(new KeySample(500, 1), 25)).ToList();
        var result = SplitPlanner.Plan(new HashRange(0, 1000), samples, 2, Settings, weightByBytes: false);

        Assert.Null(result.Plan);
        Assert.Equal(SplitDecline.HotKey, result.Declined);
        Assert.Equal(0.25, result.HotKeyShare);
    }

    [Fact]
    public void Without_key_samples_the_range_is_split_into_equal_widths()
    {
        var range = new HashRange(1000, 1999);
        var result = SplitPlanner.Plan(range, [], 4, Settings, weightByBytes: true);

        Assert.Equal(range.EqualSplitPoints(4), result.Plan!.Points);
        Assert.Equal(SplitDecline.NoSplitPoint, SplitPlanner.Plan(new HashRange(5, 5), [], 2, Settings, weightByBytes: true).Declined);
    }

    [Fact]
    public void A_sample_at_the_end_of_the_range_leaves_no_split_point()
    {
        var samples = Enumerable.Range(0, 10).Select(i => new KeySample(i < 4 ? 998UL : 1000UL, 1)).ToList();
        var result = SplitPlanner.Plan(new HashRange(0, 1000), samples, 2, Settings with { HotKeyRatio = 1 }, weightByBytes: false);

        Assert.Equal(SplitDecline.NoSplitPoint, result.Declined);
    }
}

public class PartitionLoadTests
{
    [Fact]
    public void Rates_are_moving_averages_over_the_window_and_history_is_kept_per_second()
    {
        var load = new PartitionLoad(1);
        var start = 1_000_000_000L;
        for (var s = 0; s < 120; s++)
            load.Record(start + (s * 1000), 1000, [.. Enumerable.Range(0, 10).Select(i => ((ulong?)(ulong)i, 100))], 60_000, 64);

        var now = start + (119 * 1000);
        Assert.Equal(new LoadRates(1000, 10), load.Rates(now, 60_000));
        Assert.Equal(new LoadRates(1000, 10), load.Rates(now, 1_000));
        Assert.Equal(new LoadRates(500, 5), load.Rates(now + 60_000, 120_000));
        Assert.Equal(new LoadRates(0, 0), load.Rates(now + 61_000, 60_000));

        var history = load.History(now);
        Assert.Equal(PartitionLoad.HistorySeconds, history.Count);
        Assert.Equal(120, history.Count(p => p.Messages == 10));
        Assert.Equal(now / 1000, history[^1].UnixSecond);
    }

    [Fact]
    public void The_key_sample_is_bounded_and_covers_the_last_one_to_two_windows()
    {
        var load = new PartitionLoad(1);
        load.Record(0, 100, [.. Enumerable.Range(0, 5000).Select(i => ((ulong?)(ulong)i, 1))], 60_000, 100);
        Assert.Equal(100, load.Samples().Count);

        load.Record(61_000, 100, [((ulong?)99_999UL, 1)], 60_000, 100);
        Assert.Equal(101, load.Samples().Count); // previous window plus the new one

        load.Record(122_000, 100, [((ulong?)88_888UL, 1), (null, 1)], 60_000, 100);
        Assert.Equal([99_999UL, 88_888UL], load.Samples().Select(s => s.Hash)); // keyless records are not sampled
    }
}
