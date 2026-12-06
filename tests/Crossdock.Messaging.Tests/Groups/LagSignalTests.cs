using Crossdock.Messaging.Autoscaling;
using Crossdock.Messaging.Groups;
using Crossdock.Messaging.Topics;
using Microsoft.Extensions.Time.Testing;
using static Crossdock.Messaging.Tests.TopicTestKit;

namespace Crossdock.Messaging.Tests.Groups;

/// <summary>Consumer-lag growth as an auto-scaler split signal, on a FakeTimeProvider (one evaluation per simulated second).</summary>
public sealed class LagSignalTests : IAsyncLifetime
{
    private readonly FakeTimeProvider _time = new(GroupTestKit.Start);
    private MessagingTestHost _host = null!;

    public async Task InitializeAsync() =>
        _host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { Time = _time, BackgroundServices = false });

    public async Task DisposeAsync() => await _host.DisposeAsync();

    /// <summary>Write limits out of reach, so only the lag signal (default 100 msg/s) can split.</summary>
    private static AutoscaleSettings LagOnly => AutoscaleSettings.Default with { SplitMessagesPerSecond = 1_000_000, SplitBytesPerSecond = 1_000_000_000 };

    private async Task DriveAsync(string topic, int seconds, int perSecond, GroupMember? consumer = null)
    {
        var autoscaler = _host.Get<PartitionAutoscaler>();
        var coordinator = _host.Get<GroupCoordinator>();
        for (var s = 0; s < seconds; s++)
        {
            await _host.PublishAsync(topic, [.. Enumerable.Range(0, perSecond).Select(i => Message(i, s))]);
            if (consumer is not null)
                await consumer.DrainAsync();
            await coordinator.TickAsync();
            await autoscaler.EvaluateAsync();
            _time.Advance(TimeSpan.FromSeconds(1));
        }
    }

    [Fact]
    public async Task A_slow_group_s_growing_lag_splits_the_partition_and_the_decision_carries_its_numbers()
    {
        await _host.CreateTopicAsync("lagging", 1, autoscale: LagOnly);
        await _host.CreateGroupAsync("slow", topics: ["lagging"]);
        var partition = (await _host.TopicAsync("lagging")).Layout.Active[0].Id;

        // 150 msg/s written, nothing consumed: the lag grows 150 msg/s, 1.5 times the limit, for the 60-second sustain time.
        await DriveAsync("lagging", 63, 150);

        var decision = Assert.Single(_host.Get<PartitionAutoscaler>().Decisions, d => d.Topic == "lagging" && d.Action == AutoscaleAction.Split);
        Assert.Equal(AutoscaleReason.LagAboveLimit, decision.Reason);
        Assert.Equal([partition], decision.Partitions);
        Assert.InRange(decision.LoadRatios[ConsumerLagSignal.SignalName], 1.45, 1.55);
        Assert.True(decision.LoadRatios[WriteMessagesSignal.SignalName] < 0.01);
        Assert.Contains("growing 150.0 msg/s against a limit of 100 msg/s", decision.Detail, StringComparison.Ordinal);
        Assert.Equal(2, decision.Created.Count);
    }

    [Fact]
    public async Task A_group_that_keeps_up_adds_no_lag_load()
    {
        await _host.CreateTopicAsync("keeping-up", 1, autoscale: LagOnly);
        await _host.CreateGroupAsync("fast", topics: ["keeping-up"]);
        var member = await _host.JoinAsync("fast");

        await DriveAsync("keeping-up", 70, 150, member);

        Assert.DoesNotContain(_host.Get<PartitionAutoscaler>().Decisions, d => d.Topic == "keeping-up" && d.Action == AutoscaleAction.Split);
        var topic = await _host.TopicAsync("keeping-up");
        var ratio = _host.Get<ConsumerLagSignal>().LoadRatio(topic, topic.Map.Active[0], LagOnly, _time.GetUtcNow().ToUnixTimeMilliseconds());
        Assert.Equal(0, ratio);
    }

    [Fact]
    public void The_lag_limit_must_be_positive() =>
        Assert.Contains((AutoscaleSettings.Default with { SplitLagGrowthPerSecond = 0 }).Validate(), p => p.Contains("lag", StringComparison.Ordinal));
}
