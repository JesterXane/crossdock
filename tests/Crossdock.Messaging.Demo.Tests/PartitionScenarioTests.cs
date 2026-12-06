using Crossdock.Messaging.Demo.Scenarios;

namespace Crossdock.Messaging.Demo.Tests;

/// <summary>The MSG 2 demo scenarios, run without pauses or colors: what they found and what they said.</summary>
public sealed class PartitionScenarioTests : IDisposable
{
    private readonly string _directory = Path.Combine(Path.GetTempPath(), $"crossdock-demo-tests-{Guid.NewGuid():N}");
    private readonly StringWriter _output = new();

    public PartitionScenarioTests() => Directory.CreateDirectory(_directory);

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
    public async Task Hash_ranges_shows_8_partitions_tiling_the_space_and_1000_keys_spread_over_them()
    {
        var outcome = await new HashRangesScenario(Narrator(), _directory).RunAsync();

        Assert.True(DemoRunner.Succeeded(outcome));
        Assert.Equal(20_000, outcome.MessagesPerPartition.Sum());
        // Deterministic: the keys and the ranges are fixed, so the counts are too.
        Assert.Equal([2_220, 2_480, 2_800, 2_460, 2_320, 2_360, 2_960, 2_400], outcome.MessagesPerPartition);

        var text = _output.ToString();
        Assert.Contains("|     P0    |     P1    |", text);
        Assert.Contains("P7         E000-FFFF", text);
        Assert.Contains("key-0000  xxHash64 47D92E149DEB2767  ->  P2 [4000-5FFF]", text);
        Assert.Contains("OK  20,000 messages over 8 partitions", text);
        Assert.DoesNotContain("\e[", text, StringComparison.Ordinal);
    }

    [Fact]
    public async Task Live_split_goes_from_8_to_16_partitions_with_nothing_lost_duplicated_or_out_of_order()
    {
        var outcome = await new LiveRepartitionScenario(Narrator(), _directory, merge: false) { TrafficMs = 300 }.RunAsync();

        Assert.True(DemoRunner.Succeeded(outcome, expectedActive: 16), outcome.ToString());
        Assert.Equal(8, outcome.SealedPartitions);
        var text = _output.ToString();
        Assert.Contains("|-- P0a [0000-0FFF] active", text);
        Assert.Contains("`-- P0b [1000-1FFF] active", text);
        Assert.Matches(@"P0 \[0000-1FFF\] sealed at end offset \d", text);
        Assert.Contains("OK  0 out of order", text);
        Assert.Contains("OK  0 lost", text);
        Assert.Contains("OK  0 duplicated", text);
        Assert.DoesNotContain("FAIL", text);
    }

    [Fact]
    public async Task Merge_goes_from_16_partitions_back_to_8_with_nothing_lost_duplicated_or_out_of_order()
    {
        var outcome = await new LiveRepartitionScenario(Narrator(), _directory, merge: true) { TrafficMs = 300 }.RunAsync();

        Assert.True(DemoRunner.Succeeded(outcome, expectedActive: 8), outcome.ToString());
        Assert.Equal(24, outcome.SealedPartitions);
        var text = _output.ToString();
        Assert.Contains("|     M0    |     M1    |", text);
        Assert.Contains("(merge of P0a + P0b)", text);
        Assert.DoesNotContain("FAIL", text);
    }

    [Fact]
    public async Task Per_key_order_reads_100000_messages_back_with_0_out_of_order_lost_or_duplicated()
    {
        var outcome = await new PerKeyOrderScenario(Narrator(), _directory).RunAsync();

        Assert.True(DemoRunner.Succeeded(outcome));
        Assert.Equal(new PerKeyOrderOutcome(100_000, 1000, 8, 100_000, 0, 0, 0), outcome);
        var text = _output.ToString();
        Assert.Contains("read 100,000", text);
        Assert.Contains("OK  0 out of order", text);
    }

    [Fact]
    public void A_colored_panel_is_redrawn_in_place_and_a_plain_one_is_written_once()
    {
        var colored = new StringWriter();
        var narrator = new Narrator(colored, color: true, pace: 0);
        narrator.Panel(["a", "b"]);
        narrator.Panel(["c"]);
        narrator.EndPanel();
        Assert.Equal("\r    a\e[K\n\r    b\e[K\n\e[2A\r    c\e[K\n\r\e[K\n", colored.ToString());

        var plain = new StringWriter();
        var quiet = new Narrator(plain, color: false, pace: 0);
        quiet.Panel(["a", "b"]);
        quiet.Panel(["c"]);
        quiet.EndPanel();
        Assert.Equal("    c" + Environment.NewLine, plain.ToString());
    }
}

/// <summary>The auto-scaler scenario on its simulated clock: every rule shows up in the decision log with its numbers.</summary>
public sealed class AutoscaleScenarioTests : IDisposable
{
    private readonly string _directory = Path.Combine(Path.GetTempPath(), $"crossdock-demo-tests-{Guid.NewGuid():N}");
    private readonly StringWriter _output = new();

    public AutoscaleScenarioTests() => Directory.CreateDirectory(_directory);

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

    [Fact]
    public async Task The_autoscale_scenario_shows_every_rule_with_its_numbers()
    {
        var outcome = await new AutoscaleScenario(new Narrator(_output, color: false, pace: 0), _directory).RunAsync();

        Assert.True(DemoRunner.Succeeded(outcome), outcome.ToString());

        // The simulated clock makes the timing exact: over the limit from t+00:40 (the 60 s average reaches 1,000 msg/s),
        // split 60 s later; re-split once the 300 s cooldown ends; merges 600 s after the quiet topic is created.
        Assert.Equal(40, outcome.AboveSinceSecond);
        Assert.Equal(100, outcome.SplitAtSecond);
        Assert.Equal(400, outcome.ResplitAtSecond);
        Assert.Equal(9, outcome.Decisions);

        var text = _output.ToString();
        Assert.Contains("SPLIT  LoadAboveLimit  \"orders\" P0 [0000-FFFF] -> P0a", text);
        Assert.Contains("vs limit 1,000 (ratio 1.48)", text);
        Assert.Contains("at or over the limit since t+00:40: 60 s >= 60 s", text);
        Assert.Matches(@"split point [3-5][0-9A-F]{3} = load-weighted median of the sampled keys; range middle 8000", text);
        Assert.Contains("DECLINED  Cooldown  \"orders\"", text);
        Assert.Matches(@"cooldown: in cooldown for \d+ s more; made at t\+01:40, cooldown 300 s after a split or merge", text);
        Assert.Contains("DECLINED  HotKey  \"events\" P0 [0000-FFFF]", text);
        Assert.Matches(@"hot key: one key is \d\d\.\d% of \d+ samples, guard 25%", text);
        Assert.Contains("4-way: ratio 4.92 >= 4.0x", text);
        Assert.Contains("\"audit\", auto-scaling off: 4,916.7 msg/s = 4.92x the limit for 72 s, 0 decisions, still 1 partition.", text);
        Assert.Contains("MERGE  LoadBelowMergeLimit  \"returns\" P0 [0000-3FFF] + P1 [4000-7FFF] -> M0 [0000-7FFF]", text);
        Assert.Contains("since t+10:03: 600 s >= 600 s", text);
        Assert.DoesNotContain("FAIL", text);
        Assert.DoesNotContain("\e[", text, StringComparison.Ordinal);
    }
}
