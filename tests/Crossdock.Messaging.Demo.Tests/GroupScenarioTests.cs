using Crossdock.Messaging.Demo.Scenarios;

namespace Crossdock.Messaging.Demo.Tests;

/// <summary>The MSG 4 demo scenarios, run without pauses or colors: what they found and what they said.</summary>
public sealed class GroupScenarioTests : IDisposable
{
    private readonly string _directory = Path.Combine(Path.GetTempPath(), $"crossdock-demo-tests-{Guid.NewGuid():N}");
    private readonly StringWriter _output = new();

    public GroupScenarioTests() => Directory.CreateDirectory(_directory);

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

    [Fact]
    public async Task Head_of_line_fast_keys_finish_before_the_first_slow_message_and_every_key_is_in_order()
    {
        var outcome = await new HeadOfLineScenario(Narrator(), _directory).RunAsync();

        Assert.True(DemoRunner.Succeeded(outcome), outcome.ToString());
        Assert.Equal(25_000, outcome.SerialFastDoneMs);
        Assert.InRange(outcome.SlowDoneMs, 25_000, 25_500);
        var text = _output.ToString();
        Assert.Contains("fast keys (999)    ########################################  4,995 / 4,995   done at", text);
        Assert.Contains("before the slow key's first message (5.0 s); serial: 25.0 s.", text);
        Assert.Contains("OK  5,000 messages processed, every key in order: 0 out of order, 0 duplicates.", text);
        Assert.DoesNotContain("FAIL", text);
        Assert.DoesNotContain("\e[", text, StringComparison.Ordinal);
    }

    [Fact]
    public async Task Member_kill_redelivers_exactly_the_unacked_messages_after_the_session_timeout_and_after_a_process_kill()
    {
        var outcome = await new MemberKillScenario(Narrator(), _directory).RunAsync();

        Assert.True(DemoRunner.Succeeded(outcome), outcome.ToString());
        Assert.Equal(45, outcome.DeclaredDeadAtSecond);
        Assert.Equal(600, outcome.ProcessLeased);
        Assert.Equal(398, outcome.ProcessAcked); // the offsets not a multiple of 3; the keys (fixed) decide each partition's count
        var text = _output.ToString();
        Assert.Contains("DEAD   dock-a missed its session timeout at +45 s", text);
        Assert.Contains("acked, redelivered        0", text);
        Assert.DoesNotContain("FAIL", text);
    }

    [Fact]
    public async Task Cooperative_rebalance_pauses_only_the_moved_partitions()
    {
        var outcome = await new CooperativeRebalanceScenario(Narrator(), _directory).RunAsync();

        Assert.True(DemoRunner.Succeeded(outcome), outcome.ToString());
        Assert.Equal(3, outcome.Moved.Count);
        Assert.Empty(outcome.Moved.Intersect(outcome.Kept));
        var text = _output.ToString();
        Assert.Contains("JOIN   dock-b joins at 3.0 s:", text);
        Assert.Contains("partitions dock-a kept never stopped: a delivery every 100 ms tick (longest gap 100 ms).", text);
        Assert.DoesNotContain("FAIL", text);
    }

    [Fact]
    public async Task Split_while_consuming_hands_the_children_to_the_parent_s_owner_once_drained()
    {
        var outcome = await new SplitWhileConsumingScenario(Narrator(), _directory).RunAsync();

        Assert.True(DemoRunner.Succeeded(outcome), outcome.ToString());
        var text = _output.ToString();
        Assert.Contains("waiting for its parent", text);
        Assert.Contains("sealed, drained", text);
        Assert.Contains("OK  800 messages processed across the split, every key in order: 0 out of order, 0 duplicates.", text);
        Assert.DoesNotContain("FAIL", text);
    }

    [Fact]
    public async Task Lag_split_decides_for_LagAboveLimit_with_its_numbers()
    {
        var outcome = await new LagSplitScenario(Narrator(), _directory) { MillisecondsPerSecond = 0 }.RunAsync();

        Assert.True(DemoRunner.Succeeded(outcome), outcome.ToString());
        Assert.Equal("LagAboveLimit", outcome.Reason.ToString());
        Assert.Equal(120.0, outcome.GrowthPerSecond, 1);
        Assert.Equal(61, outcome.SplitAtSecond);
        var text = _output.ToString();
        Assert.Contains("SPLIT   second 61: reason LagAboveLimit, lag load ratio 1.20, 2 children", text);
        Assert.Contains("consumer lag of group billing is 7,440 messages, growing 120.0 msg/s against a limit of 100 msg/s.", text);
        Assert.DoesNotContain("FAIL", text);
    }
}
