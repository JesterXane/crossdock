using Crossdock.Messaging.Demo.Scenarios;

namespace Crossdock.Messaging.Demo.Tests;

/// <summary>The MSG 9 demo scenarios, run without pauses or colors: what they found and what they said.</summary>
public sealed class OutboxScenarioTests : IDisposable
{
    private readonly string _directory = Path.Combine(Path.GetTempPath(), $"crossdock-demo-tests-{Guid.NewGuid():N}");
    private readonly StringWriter _output = new();

    public OutboxScenarioTests() => Directory.CreateDirectory(_directory);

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
    public async Task An_event_committed_before_a_stop_waits_in_the_outbox_and_is_delivered_once_after_the_restart()
    {
        var outcome = await new OutboxRestartScenario(Narrator(), _directory).RunAsync();

        Assert.True(DemoRunner.Succeeded(outcome), outcome + Environment.NewLine + _output);
        var text = _output.ToString();
        Assert.Contains("outbox rows waiting: 1   warehouse reserved for SKU-0042: 0", text);
        Assert.Contains("delivered: 1   warehouse reserved for SKU-0042: 5   outbox rows: 0   inbox rows: 1", text);
        Assert.Contains("OK  The event waited in the outbox through the stop and was delivered once after the restart.", text);
        AssertClean();
    }

    [Fact]
    public async Task The_same_event_delivered_twice_reserves_the_stock_once()
    {
        var outcome = await new OutboxDuplicateScenario(Narrator(), _directory).RunAsync();

        Assert.True(DemoRunner.Succeeded(outcome), outcome + Environment.NewLine + _output);
        var text = _output.ToString();
        Assert.Matches(@"delivery 1  event [0-9a-f]{8}  handled    reserved SKU-0007: 3", text);
        Assert.Matches(@"delivery 2  event [0-9a-f]{8}  skipped    \(inbox already has handler reserve-stock \+ this id\)", text);
        Assert.Contains("reserved SKU-0007: 3   inbox rows: 1", text);
        Assert.Contains("OK  Two deliveries, one effect: the stock was reserved once (3, not 6).", text);
        AssertClean();
    }

    [Fact]
    public async Task A_handler_that_fails_five_times_puts_the_event_in_its_dead_letter_queue()
    {
        var outcome = await new OutboxPoisonScenario(Narrator(), _directory).RunAsync();

        Assert.True(DemoRunner.Succeeded(outcome), outcome + Environment.NewLine + _output);
        var text = _output.ToString();
        for (var attempt = 1; attempt <= 5; attempt++)
            Assert.Contains($"attempt {attempt}  failed  InvalidOperationException: no bin is set up for SKU-0666", text);
        Assert.Contains("reason NACK   attempts 5   detail \"InvalidOperationException: no bin is set up for SKU-0666\"", text);
        Assert.Contains("reserved SKU-0001: 4   reserved SKU-0666: 0", text);
        Assert.Contains("OK  After 5 failed attempts the event is in the dead-letter queue, nothing of it was kept, and the other order went through.", text);
        AssertClean();
    }

    [Fact]
    public async Task A_rolled_back_transaction_publishes_nothing()
    {
        var outcome = await new OutboxRollbackScenario(Narrator(), _directory).RunAsync();

        Assert.True(DemoRunner.Succeeded(outcome), outcome + Environment.NewLine + _output);
        var text = _output.ToString();
        Assert.Contains("orders: 0   outbox rows: 0   published by a dispatcher pass: 0", text);
        Assert.Contains("published: 1   handled by the warehouse: 1 (SKU-0200)", text);
        Assert.Contains("OK  The rolled-back order left no event to publish; only the committed order reached the warehouse.", text);
        AssertClean();
    }

    [Fact]
    public void The_outbox_group_runs_all_four()
    {
        var succeeded = DemoRunner.Run("outbox", Narrator());
        var text = _output.ToString();
        Assert.True(succeeded, text);
        Assert.Contains("Outbox: an event committed before a stop is delivered after the restart", text);
        Assert.Contains("Inbox: the same event delivered twice has its effect once", text);
        Assert.Contains("Inbox: a handler that fails 5 times puts the event in its dead-letter queue", text);
        Assert.Contains("Outbox: a rolled-back transaction publishes nothing", text);
        AssertClean();
    }
}
