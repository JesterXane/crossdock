using Crossdock.Wire.Events;
using Crossdock.Wire.Requests;
using Crossdock.Messaging.Demo.Scenarios;

namespace Crossdock.Messaging.Demo.Tests;

/// <summary>The MSG 8 demo scenarios, run without pauses or colors: what they found and what they said.</summary>
public sealed class RequestReplyScenarioTests : IDisposable
{
    private readonly string _directory = Path.Combine(Path.GetTempPath(), $"crossdock-demo-tests-{Guid.NewGuid():N}");
    private readonly StringWriter _output = new();

    public RequestReplyScenarioTests() => Directory.CreateDirectory(_directory);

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
    public async Task A_thousand_callers_on_three_instances_each_get_their_own_reply()
    {
        var outcome = await new RpcScenario(Narrator(), _directory).RunAsync();

        Assert.True(DemoRunner.Succeeded(outcome), outcome + Environment.NewLine + _output);
        var text = _output.ToString();
        Assert.Contains("OK  All 1,000 callers got their own reply (334 + 333 + 333 per instance), matched by 1,000 distinct correlation ids.", text);
        Assert.Contains("OK  Nothing was late or unmatched; the audit holds 0 rows (only exceptions are stored).", text);
        Assert.Contains("web-1     ##############################  334/334     0", text);
        AssertClean();
    }

    [Fact]
    public async Task A_request_with_a_slow_responder_times_out_at_exactly_tick_2_and_the_late_reply_is_recorded()
    {
        var outcome = await new RpcTimeoutScenario(Narrator(), _directory).RunAsync();

        Assert.True(DemoRunner.Succeeded(outcome), outcome + Environment.NewLine + _output);
        Assert.Equal(RequestErrorCode.TimedOut, outcome.Error);
        var text = _output.ToString();
        Assert.Contains("tick 001  09:01:59.999  caller: waiting", text);
        Assert.Contains("tick 002  09:02:00.000  caller: Result.Failure(TimedOut): No reply within 00:02:00.", text);
        Assert.Contains("OK  The caller got a typed TimedOut error (a value, not an exception) at exactly tick 002.", text);
        Assert.Contains("TIMED_OUT  replied by svc:stock-1  at tick 003", text);
        AssertClean();
    }

    [Fact]
    public async Task A_cancelled_request_never_reaches_a_responder()
    {
        var outcome = await new RpcCancelScenario(Narrator(), _directory).RunAsync();

        Assert.True(DemoRunner.Succeeded(outcome), outcome + Environment.NewLine + _output);
        var text = _output.ToString();
        Assert.Contains("CancelAsync → True; the caller's result → Result.Failure(Cancelled)", text);
        Assert.Contains("delivered to the responder: SKU-0101, SKU-0103", text);
        Assert.Contains("skipped by system at tick 002", text);
        Assert.Contains("OK  SKU-0102 never reached a responder; SKU-0101 and SKU-0103 were answered.", text);
        AssertClean();
    }

    [Fact]
    public void The_request_reply_group_runs_all_three()
    {
        var succeeded = DemoRunner.Run("request-reply", Narrator());
        var text = _output.ToString();
        Assert.True(succeeded, text);
        Assert.Contains("Request/reply: 1,000 callers at once, each gets its own reply", text);
        Assert.Contains("Request/reply: a typed timeout at exactly the set time, and the late reply recorded", text);
        Assert.Contains("Request/reply: a cancelled request never reaches a responder", text);
        AssertClean();
    }
}
