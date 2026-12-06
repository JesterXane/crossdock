using Crossdock.Messaging.Demo.Scenarios;

namespace Crossdock.Messaging.Demo.Tests;

/// <summary>
/// Runs the demo's scenarios without pauses or colors (smaller logs for the crash scenario) and checks both what they
/// found and what they said.
/// </summary>
public sealed class DemoScenarioTests : IDisposable
{
    private readonly string _directory = Path.Combine(Path.GetTempPath(), $"crossdock-demo-tests-{Guid.NewGuid():N}");
    private readonly StringWriter _output = new();

    public DemoScenarioTests() => Directory.CreateDirectory(_directory);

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
    public void Crash_recovery_kills_the_writer_truncates_the_torn_tail_and_reads_every_record_back()
    {
        var scenario = new CrashRecoveryScenario(Narrator(), _directory)
        {
            TotalRecords = 6_000,
            KillAfterRecords = 2_500,
            SegmentBytes = 32 * 1024,
            BatchDelayMs = 0,
        };

        var outcome = scenario.Run();

        Assert.True(DemoRunner.Succeeded(outcome), outcome.ToString());
        Assert.False(outcome.CleanShutdownAfterKill);
        Assert.True(outcome.LastAcknowledgedBeforeKill >= 2_499, outcome.ToString());
        Assert.True(outcome.TruncatedBytes >= outcome.TornBatchBytes && outcome.TornBatchBytes > 0, outcome.ToString());
        Assert.True(outcome.RecoveredLogEnd > outcome.LastAcknowledgedBeforeKill, outcome.ToString());
        Assert.Equal(6_000, outcome.RecordsReadBack);
        Assert.Equal(6_000, outcome.FinalLogEnd);
        Assert.True(outcome.EveryRecordMatches, outcome.ToString());

        var text = _output.ToString();
        Assert.Contains(" KILL ", text);
        Assert.Contains("The scan stopped at the torn batch: BadCrc.", text);
        Assert.Contains($"OK  Truncated {outcome.TruncatedBytes:N0} bytes", text);
        Assert.Contains("OK  Read back 6,000 records", text);
        Assert.DoesNotContain("FAIL", text);
        Assert.DoesNotContain("\e[", text);
    }

    [Fact]
    public void The_kill_lands_before_the_writer_can_close_its_log_even_at_the_last_record()
    {
        // On a fast machine (Linux CI) the writer used to finish every record and close the log cleanly before the kill
        // arrived. Killing at the very last record makes that race certain without the writer's hold.
        var scenario = new CrashRecoveryScenario(Narrator(), _directory)
        {
            TotalRecords = 3_000,
            KillAfterRecords = 3_000,
            SegmentBytes = 32 * 1024,
            BatchDelayMs = 0,
        };

        var outcome = scenario.Run();

        Assert.False(outcome.CleanShutdownAfterKill, outcome.ToString());
        Assert.Equal(2_999, outcome.LastAcknowledgedBeforeKill);
        Assert.Equal(3_000, outcome.RecoveredLogEnd);
        Assert.Equal(3_000, outcome.FinalLogEnd);
        Assert.Equal(3_000, outcome.RecordsReadBack);
        Assert.True(outcome.EveryRecordMatches, outcome.ToString());
        Assert.True(DemoRunner.Succeeded(outcome), outcome.ToString());
    }

    [Fact]
    public void Compaction_keeps_the_latest_record_per_key_then_drops_the_tombstone_after_its_retention()
    {
        var outcome = new CompactionScenario(Narrator(), _directory) { DeleteRetentionMs = 1_500 }.Run(); // counted from the write: room for a slow, loaded machine

        Assert.True(DemoRunner.Succeeded(outcome));
        Assert.Equal(12, outcome.Before.Records.Count);
        Assert.Equal(
            [(7L, "customer-1", "city=Bath"), (8, "customer-3", "city=Wells"), (9, "customer-5", "city=Ripon"), (10, "customer-4", "city=Cork"), (11, "customer-2", null)],
            outcome.AfterCompaction.Records);
        Assert.Equal(7, outcome.RecordsRemoved);
        Assert.Equal(outcome.AfterCompaction.Records.Take(4), outcome.AfterTombstoneRetention.Records);
        Assert.Equal(1, outcome.TombstonesRemoved);

        var text = _output.ToString();
        Assert.Contains("(tombstone)", text);
        Assert.Contains("OK  Removed 7 records", text);
        Assert.Contains("OK  Removed 1 tombstone", text);
    }

    [Fact]
    public void Narration_is_colored_unless_turned_off()
    {
        var colored = new StringWriter();
        new Narrator(colored, color: true, pace: 0).Good("done");
        Assert.Equal("  \e[1;32mOK\e[0m  done" + Environment.NewLine, colored.ToString());

        var plain = new StringWriter();
        new Narrator(plain, color: false, pace: 0).Good("done");
        Assert.Equal("  OK  done" + Environment.NewLine, plain.ToString());
    }
}
