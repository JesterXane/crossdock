using Crossdock.Messaging.Demo.Scenarios;

namespace Crossdock.Messaging.Demo.Tests;

/// <summary>The MSG 7 demo scenarios, run without pauses or colors: what they found and what they said.</summary>
public sealed class SchedulingScenarioTests : IDisposable
{
    private readonly string _directory = Path.Combine(Path.GetTempPath(), $"crossdock-demo-tests-{Guid.NewGuid():N}");
    private readonly StringWriter _output = new();

    public SchedulingScenarioTests() => Directory.CreateDirectory(_directory);

    public void Dispose()
    {
        try
        {
            Directory.Delete(_directory, recursive: true);
        }
        catch (IOException)
        {
            // Best effort.
        }
    }

    private Narrator Narrator() => new(_output, color: false, pace: 0);

    private void AssertClean()
    {
        var text = _output.ToString();
        Assert.DoesNotContain("FAIL", text);
        Assert.DoesNotContain("\e[", text, StringComparison.Ordinal);
    }

    [Fact]
    public async Task A_message_scheduled_for_tick_100_is_delivered_at_tick_100_also_after_a_restart_at_tick_50()
    {
        var outcome = await new ScheduleScenario(Narrator(), _directory) { MillisecondsPerTick = 0 }.RunAsync();

        Assert.True(DemoRunner.Succeeded(outcome), outcome.ToString());
        Assert.Equal(100, outcome.DeliveredAt["order-1042"]);
        var text = _output.ToString();
        Assert.Contains("tick 050: broker stopped; started again on the same files", text);
        Assert.Contains("The delay log was read back: 2 messages still waiting, due at ticks 75 and 100.", text);
        Assert.Contains("OK  order-1042 was due at tick 100 and delivered at tick 100: not before, not later.", text);
        Assert.Contains("OK  The restart at tick 050 lost nothing and delivered nothing twice.", text);
        AssertClean();
    }

    [Fact]
    public async Task A_cancelled_message_is_never_delivered_and_the_cancel_is_audited_with_its_actor()
    {
        var outcome = await new CancelScenario(Narrator(), _directory).RunAsync();

        Assert.True(DemoRunner.Succeeded(outcome), outcome.ToString());
        var text = _output.ToString();
        Assert.Contains("Cancelling it again is refused: AlreadyCancelled", text);
        Assert.Contains("Cancelling order-2001 now is refused: AlreadyReleased", text);
        Assert.Contains("OK  order-2002 was never delivered; order-2001 and order-2003 were, at tick 20.", text);
        Assert.Contains("CANCELLED   demo:ops", text);
        AssertClean();
    }

    [Fact]
    public async Task Expired_messages_are_dead_lettered_with_reason_EXPIRED_and_park_nothing()
    {
        var outcome = await new TtlScenario(Narrator(), _directory).RunAsync();

        Assert.True(DemoRunner.Succeeded(outcome), outcome.ToString());
        var text = _output.ToString();
        Assert.Contains("order-3001  EXPIRED          1  tick 003", text);
        Assert.Contains("OK  3 expired messages were dead-lettered with reason EXPIRED, never delivered.", text);
        AssertClean();
    }

    [Fact]
    public async Task With_a_backlog_in_every_lane_high_is_served_first_and_low_within_the_fairness_bound()
    {
        var outcome = await new PriorityScenario(Narrator(), _directory) { MillisecondsPerDelivery = 0 }.RunAsync();

        Assert.True(DemoRunner.Succeeded(outcome), outcome.Served);
        var text = _output.ToString();
        Assert.Contains("The first 7 deliveries: HNHLHNH", text);
        Assert.Contains("OK  While every lane had a backlog, every 7 deliveries in a row were 4 high, 2 normal and 1 low.", text);
        Assert.Contains("OK  High was served first: all 70 by delivery 122; low got 17 meanwhile, never waiting more than 6 deliveries in a row.", text);
        AssertClean();
    }
}
