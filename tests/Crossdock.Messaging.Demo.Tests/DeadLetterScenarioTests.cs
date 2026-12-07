using Crossdock.Messaging.Demo.Scenarios;

namespace Crossdock.Messaging.Demo.Tests;

/// <summary>The MSG 5 demo scenarios, run without pauses or colors: what they found and what they said.</summary>
public sealed class DeadLetterScenarioTests : IDisposable
{
    private readonly string _directory = Path.Combine(Path.GetTempPath(), $"crossdock-demo-tests-{Guid.NewGuid():N}");
    private readonly StringWriter _output = new();

    public DeadLetterScenarioTests() => Directory.CreateDirectory(_directory);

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
    public async Task Poison_retries_within_each_backoff_while_the_healthy_keys_finish_then_dead_letters_and_parks()
    {
        var outcome = await new PoisonScenario(Narrator(), _directory).RunAsync();

        Assert.True(DemoRunner.Succeeded(outcome), outcome.ToString());
        Assert.Equal(400, outcome.HealthyDoneMs);
        Assert.Equal([1_000L, 2_000, 4_000, 8_000], outcome.BackoffMs);
        Assert.Equal([400L, 1_600, 2_500, 5_700], outcome.WaitedMs); // the seeded jitter: the same every run
        var text = _output.ToString();
        Assert.Contains("100 healthy keys   ########################################  500 / 500   done at 0.4 s", text);
        Assert.Contains("attempt 5 failed at 10.2 s  no attempts left: to the dead-letter queue", text);
        Assert.Contains("OK  After attempt 5 it is in the dead-letter queue and key-0000 is parked: its 4 later messages wait, in order.", text);
        AssertClean();
    }

    [Fact]
    public async Task Parked_shows_the_letter_with_its_reason_and_attempts_the_reserved_headers_and_the_held_messages()
    {
        var outcome = await new ParkedScenario(Narrator(), _directory).RunAsync();

        Assert.True(DemoRunner.Succeeded(outcome), outcome.ToString());
        Assert.Equal(
            ["__dlq.version", "__dlq.id", "__dlq.reason", "__dlq.reason.detail", "__dlq.attempts", "__dlq.group", "__dlq.source.topic", "__dlq.source.partition",
                "__dlq.source.offset", "__dlq.source.timestamp"],
            outcome.HeaderNames);
        var text = _output.ToString();
        Assert.Contains("queue          __dlq.pickers.orders", text);
        Assert.Contains("reason         NACK: \"cannot parse SKU\"", text);
        Assert.Contains("attempts       5", text);
        Assert.Contains("OK  Lag 5 = 5 held: the lag signal of the auto-scaler counts 0", text);
        AssertClean();
    }

    [Fact]
    public async Task Restart_keeps_the_attempt_count_and_the_park()
    {
        var outcome = await new RestartScenario(Narrator(), _directory).RunAsync();

        Assert.True(DemoRunner.Succeeded(outcome), outcome.ToString());
        var text = _output.ToString();
        Assert.Contains("key-0000:0 delivered as attempt 3: failed", text);
        Assert.Contains("OK  The attempt count survived the restart: the next delivery was attempt 3, and attempt 5 was the last.", text);
        Assert.Contains("OK  One dead letter, not two: the restart did not write it again.", text);
        AssertClean();
    }

    [Fact]
    public async Task Redrive_processes_the_letter_then_the_held_messages_in_order_once_each()
    {
        var outcome = await new RedriveScenario(Narrator(), _directory).RunAsync();

        Assert.True(DemoRunner.Succeeded(outcome), outcome.ToString());
        Assert.Equal(["key-0000:0", "key-0000:1", "key-0000:2", "key-0000:3", "key-0000:4"], outcome.Delivered);
        var text = _output.ToString();
        Assert.Contains("key-0000:0   attempt 1   from the dead-letter queue (offset 0), original offset 0", text);
        Assert.Contains("OK  key-0000:0 to :4 processed in their original order, once each: 0 out of order, 0 duplicates.", text);
        AssertClean();
    }

    [Fact]
    public async Task Filters_find_their_letters_and_every_action_is_audited_with_its_actor()
    {
        var outcome = await new FiltersScenario(Narrator(), _directory).RunAsync();

        Assert.True(DemoRunner.Succeeded(outcome), outcome.ToString());
        Assert.Equal(["key-0002"], outcome.ByKey);
        Assert.Equal(["key-0002", "key-0003"], outcome.ByTime);
        Assert.Equal(["key-0001", "key-0004"], outcome.ByReason);
        Assert.Equal(["key-0001:0", "key-0004:0", "key-0001:1", "key-0004:1"], outcome.ProcessedAfterRedrive);
        Assert.Equal(
            ["DEAD_LETTERED", "DEAD_LETTERED", "DEAD_LETTERED", "DEAD_LETTERED", "DEAD_LETTERED", "DEAD_LETTERED", "REDRIVEN", "REDRIVE_COMPLETED", "REDRIVE_COMPLETED", "RELEASED", "DISCARDED"],
            outcome.Audit.Select(a => a.Code));
        var text = _output.ToString();
        Assert.Contains("reason contains \"timeout\"                      key-0001, key-0004", text);
        Assert.Contains("OK  Each filter found its letters; every action is recorded with its actor: 11 audit rows.", text);
        AssertClean();
    }
}
