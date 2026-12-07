using Crossdock.Messaging.Demo.Scenarios;

namespace Crossdock.Messaging.Demo.Tests;

/// <summary>The MSG 6 demo scenarios, run without pauses or colors: what they found and what they said.</summary>
public sealed class ReplayScenarioTests : IDisposable
{
    private readonly string _directory = Path.Combine(Path.GetTempPath(), $"crossdock-demo-tests-{Guid.NewGuid():N}");
    private readonly StringWriter _output = new();

    public ReplayScenarioTests() => Directory.CreateDirectory(_directory);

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
    public async Task Rewind_to_a_time_processes_exactly_the_messages_stamped_at_or_after_it_and_skips_the_stragglers()
    {
        var outcome = await new RewindTimeScenario(Narrator(), _directory).RunAsync();

        Assert.True(DemoRunner.Succeeded(outcome), outcome.ToString());
        Assert.Equal(102, outcome.FirstPass);
        var text = _output.ToString();
        Assert.Contains("key-0000:5  written at 09:05:00, stamped 09:02:30.000", text);
        Assert.Contains("round 3  20 messages again (stamped 09:03:00)", text);
        Assert.Contains("OK  40 messages processed again: exactly those stamped at or after 09:03:00, once each.", text);
        Assert.Contains("OK  The 2 stragglers, stamped before 09:03:00, were skipped: not processed twice.", text);
        AssertClean();
    }

    [Fact]
    public async Task Rewind_across_a_split_replays_the_parent_whole_then_the_children_in_per_key_order()
    {
        var outcome = await new RewindSplitScenario(Narrator(), _directory).RunAsync();

        Assert.True(DemoRunner.Succeeded(outcome), outcome.ToString());
        var text = _output.ToString();
        Assert.Contains("deliveries 1-200: parent", text);
        Assert.Contains("OK  400 messages again: the parent's 200 first, then the children's 200.", text);
        Assert.Contains("OK  Every key's messages came in order (0, 1, 2, 3), none twice.", text);
        AssertClean();
    }

    [Fact]
    public async Task New_subscribers_start_at_earliest_latest_and_a_time()
    {
        var outcome = await new StartPositionScenario(Narrator(), _directory).RunAsync();

        Assert.True(DemoRunner.Succeeded(outcome), outcome.ToString());
        var text = _output.ToString();
        Assert.Contains("audit-history  10,000 messages  (rounds 0-9)", text);
        Assert.Contains("live-alerts         0 messages  (nothing old)", text);
        Assert.Contains("since-0907      3,000 messages  (rounds 7-9)", text);
        AssertClean();
    }

    [Fact]
    public async Task A_shadow_matches_but_for_its_bug_is_isolated_and_is_promoted_after_a_drain()
    {
        var outcome = await new ShadowScenario(Narrator(), _directory).RunAsync();

        Assert.True(DemoRunner.Succeeded(outcome), outcome.ToString());
        var text = _output.ToString();
        Assert.Contains("pricing-v2  processed 200, every delivery flagged IsShadow: True, wrote 0 order rows", text);
        Assert.Contains("pricing-v2 publish to \"shipments\" (the check v2 forgot): ShadowRefused", text);
        Assert.Contains("pricing-v2 RewindGroup(\"pricing\"): ShadowRefused", text);
        Assert.Contains("matches 199   mismatches 1   missing 0   extra 0   duplicates 0", text);
        Assert.Contains("(key-0007):  live total=40.00   shadow total=40", text);
        Assert.Contains("drained in 2.0 s, 0 leases revoked", text);
        Assert.Contains("redelivered after the switch: 0; new orders processed: 10, flagged IsShadow: 0; shipments published: 10", text);
        AssertClean();
    }

    [Fact]
    public async Task The_audit_trail_records_every_action_with_its_actor_and_details()
    {
        var outcome = await new ReplayAuditScenario(Narrator(), _directory).RunAsync();

        Assert.True(DemoRunner.Succeeded(outcome), outcome.ToString());
        var text = _output.ToString();
        Assert.Contains("09:01:00  ops:alice   REWOUND          pickers (v1)           ", text);
        Assert.Contains(": 10 -> 0, 1 park cleared, 1 letter superseded", text);
        Assert.Contains("09:02:00  ops:bob     START_POSITION   reports                TIME 09:00:00", text);
        Assert.Contains("09:01:00  ops:alice   SUPERSEDED", text);
        AssertClean();
    }
}
