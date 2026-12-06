using Crossdock.Messaging.Demo.Scenarios;

namespace Crossdock.Messaging.Demo.Tests;

/// <summary>The MSG 3 demo scenarios, run without pauses or colors: what they found and what they said.</summary>
public sealed class ExchangeScenarioTests : IDisposable
{
    private readonly string _directory = Path.Combine(Path.GetTempPath(), $"crossdock-demo-tests-{Guid.NewGuid():N}");
    private readonly StringWriter _output = new();

    public ExchangeScenarioTests() => Directory.CreateDirectory(_directory);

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
    public async Task Exchange_types_routes_each_message_to_exactly_its_expected_queues()
    {
        var outcome = await new ExchangeTypesScenario(Narrator(), _directory) { HashKeys = 2_000 }.RunAsync();

        Assert.True(DemoRunner.Succeeded(outcome), outcome.ToString());
        Assert.Equal(12, outcome.Publishes);
        var text = _output.ToString();
        Assert.Contains("edi.topic    \"us.east.850\"                      all-850, us-all, us-orders", text);
        Assert.Contains("edi.topic    \"us\"                               us-all", text);
        Assert.Contains("edi.headers  format=x12, priority=high          x12-any, x12-urgent", text);
        Assert.Contains("edi.direct   \"85\"                               none (Unroutable)", text);
        Assert.Contains("OK  12 messages, each routed to exactly the queues its exchange type says", text);
        Assert.DoesNotContain("FAIL", text);
        Assert.DoesNotContain("\e[", text, StringComparison.Ordinal);
    }

    [Fact]
    public async Task Runtime_binding_reaches_every_message_published_after_the_bind_returned()
    {
        var outcome = await new RuntimeBindingScenario(Narrator(), _directory) { Messages = 300 }.RunAsync();

        Assert.True(DemoRunner.Succeeded(outcome), outcome.ToString());
        Assert.Equal(0, outcome.AuditMissing);
        Assert.Contains("missing from audit: 0", _output.ToString());
    }

    [Fact]
    public async Task Store_once_writes_25_byte_pointers_and_uses_less_space_than_copies()
    {
        var outcome = await new StoreOnceScenario(Narrator(), _directory) { Messages = 200 }.RunAsync();

        Assert.True(DemoRunner.Succeeded(outcome), outcome.ToString());
        Assert.Equal(25, outcome.PointerValueBytes);
        Assert.Equal(5 * 200 * 101L, outcome.PointerBytes); // one 101-byte pointer batch per message per queue
        var text = _output.ToString();
        Assert.Contains("     0  message                0  key PO-00000, value 1,024 bytes", text);
        Assert.Contains("     1  routing key            2  \"850\"", text);
        Assert.Contains("     2  manifest               1  5 destination queue ids, 85 bytes", text);
        Assert.Contains("batch attributes 0x8000 (pointer batch)", text);
        Assert.Matches(@"value, 25 bytes: 01 [0-9A-F]{32} 0000000000000000", text);
    }

    [Fact]
    public async Task Replay_reads_the_same_messages_three_times_including_after_a_restart()
    {
        var outcome = await new ReplayScenario(Narrator(), _directory).RunAsync();

        Assert.True(DemoRunner.Succeeded(outcome), outcome.ToString());
        Assert.Equal("offset 7  key customer-2  INV-0008 total 1004.00  (exchange log offset 21)", outcome.AfterRestart[^1]);
    }

    [Fact]
    public async Task Unroutable_shows_the_typed_error_the_alternate_exchange_and_the_default_exchange()
    {
        var outcome = await new UnroutableScenario(Narrator(), _directory).RunAsync();

        Assert.True(DemoRunner.Succeeded(outcome), outcome.ToString());
        var text = _output.ToString();
        Assert.Contains("publish to \"orders\", routing key \"999\" -> Unroutable", text);
        Assert.Contains("exchange log end offset: before 0, after 0", text);
        Assert.Contains("key \"999\" -> dead-letters, via alternate: True", text);
        Assert.Contains("default exchange, key \"no-such-queue\" -> Unroutable", text);
    }

    [Fact]
    public async Task Exchange_tree_routes_down_the_tree_once_per_queue_and_refuses_a_cycle()
    {
        var outcome = await new ExchangeTreeScenario(Narrator(), _directory).RunAsync();

        Assert.True(DemoRunner.Succeeded(outcome), outcome.ToString());
        Assert.Equal("Binding exchange 'edi.orders' to exchange 'edi' would make a cycle: 'edi' already routes to 'edi.orders'.", outcome.CycleMessage);
        Assert.Contains("\"850.partner-a\" -> credit-check, edi-audit, order-entry", _output.ToString());
    }
}
