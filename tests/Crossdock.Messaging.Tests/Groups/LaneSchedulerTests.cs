using Crossdock.Messaging.Groups.Priority;

namespace Crossdock.Messaging.Tests.Groups;

/// <summary>MSG 7: the lane order (smooth weighted round robin) and its fairness bound.</summary>
public sealed class LaneSchedulerTests
{
    private static readonly LaneSet[] EveryReadySet = [.. Enumerable.Range(1, 7).Select(m => (LaneSet)m)];

    [Fact]
    public void The_default_cycle_is_the_smooth_weighted_round_robin_order_of_4_2_1()
    {
        var cycle = new LaneCycle(LaneWeights.Default);
        Assert.Equal(
            [PriorityLane.High, PriorityLane.Normal, PriorityLane.High, PriorityLane.Low, PriorityLane.High, PriorityLane.Normal, PriorityLane.High],
            cycle.Slots);
    }

    [Theory]
    [InlineData(4, 2, 1)]
    [InlineData(1, 1, 1)]
    [InlineData(10, 3, 1)]
    [InlineData(1, 5, 9)]
    [InlineData(100, 100, 100)]
    public void Each_lane_has_exactly_its_weight_of_slots(int high, int normal, int low)
    {
        var weights = new LaneWeights(high, normal, low);
        var cycle = new LaneCycle(weights);
        Assert.Equal(weights.Total, cycle.Length);
        foreach (var lane in Enum.GetValues<PriorityLane>())
            Assert.Equal(weights.Of(lane), cycle.Slots.Count(s => s == lane));
        Assert.Equal(high >= normal && high >= low ? PriorityLane.High : cycle[0], cycle[0]);
    }

    [Fact]
    public void With_a_backlog_in_every_lane_high_is_served_first_and_every_7_deliveries_are_4_high_2_normal_1_low()
    {
        var scheduler = new LaneScheduler(new LaneCycle(LaneWeights.Default));
        var picks = Enumerable.Range(0, 700).Select(_ => scheduler.Next(LaneSet.All)!.Value).ToList();

        Assert.Equal(PriorityLane.High, picks[0]);
        for (var start = 0; start + 7 <= picks.Count; start++)
        {
            var window = picks.Skip(start).Take(7).ToList();
            Assert.Equal((4, 2, 1), (window.Count(p => p == PriorityLane.High), window.Count(p => p == PriorityLane.Normal), window.Count(p => p == PriorityLane.Low)));
        }
    }

    [Fact]
    public void An_empty_lane_is_skipped_so_no_delivery_waits_for_it()
    {
        var scheduler = new LaneScheduler(new LaneCycle(LaneWeights.Default));
        Assert.Null(scheduler.Next(LaneSet.None));
        Assert.Equal(PriorityLane.Low, scheduler.Next(LaneSet.Low));
        Assert.Equal(PriorityLane.Normal, scheduler.Next(LaneSet.Normal | LaneSet.Low)); // the cursor is past low's slot: normal's comes first
    }

    /// <summary>
    /// The bound, proved exhaustively. The scheduler's whole state is its cursor, so checking every window of 7 picks from
    /// every cursor position, under every sequence of ready sets (7 non-empty sets, so 7^7 sequences per position), covers
    /// every window that can ever happen: each lane ready at all 7 picks gets at least its weight of them.
    /// </summary>
    [Fact]
    public void A_lane_ready_the_whole_time_gets_at_least_its_weight_in_every_window_of_7_whatever_the_other_lanes_do()
    {
        var cycle = new LaneCycle(LaneWeights.Default);
        const int Window = 7;
        var sequences = (int)Math.Pow(EveryReadySet.Length, Window);
        Span<int> picks = stackalloc int[3];
        var windows = 0L;
        for (var cursor = 0; cursor < cycle.Length; cursor++)
        {
            for (var sequence = 0; sequence < sequences; sequence++)
            {
                var scheduler = new LaneScheduler(cycle, cursor);
                picks.Clear();
                var alwaysReady = LaneSet.All;
                var code = sequence;
                for (var i = 0; i < Window; i++)
                {
                    var ready = EveryReadySet[code % EveryReadySet.Length];
                    code /= EveryReadySet.Length;
                    alwaysReady &= ready;
                    var pick = scheduler.Next(ready)!.Value;
                    Assert.True(ready.Contains(pick));
                    picks[(int)pick]++;
                }

                foreach (var lane in Enum.GetValues<PriorityLane>())
                {
                    if (alwaysReady.Contains(lane) && picks[(int)lane] < cycle.Weights.Of(lane))
                        Assert.Fail($"From cursor {cursor}, sequence {sequence}: {lane} got {picks[(int)lane]} of 7.");
                }

                windows++;
            }
        }

        Assert.Equal(7L * 823_543, windows);
    }

    [Fact]
    public void Low_waits_at_most_6_deliveries_from_any_cursor_position()
    {
        var cycle = new LaneCycle(LaneWeights.Default);
        for (var cursor = 0; cursor < cycle.Length; cursor++)
        {
            var scheduler = new LaneScheduler(cycle, cursor);
            var waited = 0;
            while (scheduler.Next(LaneSet.All) != PriorityLane.Low)
                waited++;
            Assert.InRange(waited, 0, 6);
        }
    }

    [Theory]
    [InlineData(0, 2, 1)]
    [InlineData(4, 101, 1)]
    [InlineData(4, 2, -1)]
    public void Weights_outside_1_to_100_are_refused(int high, int normal, int low)
    {
        var weights = new LaneWeights(high, normal, low);
        Assert.Single(weights.Validate());
        Assert.Throws<ArgumentException>(() => new LaneCycle(weights));
    }
}
