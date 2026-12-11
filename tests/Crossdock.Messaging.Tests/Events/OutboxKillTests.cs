using System.Diagnostics;
using System.Runtime.InteropServices;
using Crossdock.Wire.Events;
using Crossdock.Wire.Requests;
using Crossdock.Eventing.Outbox;
using Microsoft.EntityFrameworkCore;
using Xunit.Abstractions;
using static Crossdock.Messaging.Tests.Events.EventsHost;

namespace Crossdock.Messaging.Tests.Events;

/// <summary>
/// The hard-kill tests of MSG 9: a child process commits an order and its event, and is killed (the whole process tree, no
/// shutdown) either before the dispatcher publishes it, or after the broker has it and before its outbox row is deleted. A
/// host restarted on the same files delivers the event, and the handler's effect happens once.
/// </summary>
public sealed class OutboxKillTests(ITestOutputHelper output) : IDisposable
{
    public const string BeforePublish = "before-publish";
    public const string AfterPublish = "after-publish";
    private readonly TempDirectory _dir = new();

    public void Dispose() => _dir.Dispose();

    [Fact]
    public async Task An_event_committed_by_a_process_killed_before_dispatch_is_delivered_once_after_the_restart()
    {
        await SubscribeConsumerAsync();
        var order = RunChild(BeforePublish);

        Assert.Equal(1, await ProducerFileAsync(_dir.Path, db => db.Set<OutboxMessage>().CountAsync(m => m.AggregateId == order)));
        var probe = new RecordingProbe();
        await using var host = await EventsHost.StartAsync(new EventsHostOptions { ContentRoot = _dir.Path, Probe = probe });
        await EventuallyAsync(async () => probe.Handled.Count == 1 && await host.OutboxCountAsync() == 0, "the event handled and its row deleted");

        var receipt = Assert.Single(await host.ReceiptsAsync());
        Assert.Equal((order, 1L), (receipt.OrderId, receipt.Sequence));
        Assert.Equal(7, (await host.ConsumerAsync(db => db.Stock.SingleAsync())).Reserved);
        Assert.Empty(probe.Duplicates);
        output.WriteLine($"killed at {BeforePublish}: order {order} delivered once after the restart");
    }

    [Fact]
    public async Task An_event_the_broker_has_from_a_process_killed_before_deleting_its_row_is_published_again_and_handled_once()
    {
        await SubscribeConsumerAsync();
        var order = RunChild(AfterPublish);

        Assert.Equal(1, await ProducerFileAsync(_dir.Path, db => db.Set<OutboxMessage>().CountAsync(m => m.AggregateId == order)));
        var probe = new RecordingProbe();
        await using var host = await EventsHost.StartAsync(new EventsHostOptions { ContentRoot = _dir.Path, Probe = probe });
        await EventuallyAsync(async () => probe.Handled.Count == 1 && probe.Duplicates.Count == 1 && await host.OutboxCountAsync() == 0,
            "both copies delivered (one handled, one skipped) and the row deleted");

        Assert.Equal(probe.Handled.Single().MessageId, probe.Duplicates.Single().MessageId);
        Assert.Equal(order, Assert.Single(await host.ReceiptsAsync()).OrderId);
        Assert.Equal(7, (await host.ConsumerAsync(db => db.Stock.SingleAsync())).Reserved);
        output.WriteLine($"killed at {AfterPublish}: published twice, handled once");
    }

    /// <summary>Starts the full host once so the consumer's queue and group exist and are bound, then stops it.</summary>
    private async Task SubscribeConsumerAsync()
    {
        var probe = new RecordingProbe();
        await using var setup = await EventsHost.StartAsync(new EventsHostOptions { ContentRoot = _dir.Path, Probe = probe });
        await EventuallyAsync(async () => await RoutableAsync(setup), "the consumer's queue bound to the producer's exchange");
    }

    internal static async Task<bool> RoutableAsync(MessagingTestHost host, string eventName = "test.order-placed")
    {
        var broker = host.Get<Crossdock.Messaging.Exchanges.ExchangeBroker>();
        return await broker.GetStateAsync(Crossdock.Messaging.Events.EventBus.ExchangeOf(ProducerModule)) is { } state
            && (await broker.ResolveAsync(state, eventName, [])).Count > 0;
    }

    /// <summary>Runs the child until it prints "at &lt;killAt&gt;", kills it there, and returns the order it placed.</summary>
    private Guid RunChild(string killAt)
    {
        var start = new ProcessStartInfo(DotnetHost()) { RedirectStandardOutput = true, RedirectStandardError = true, UseShellExecute = false };
        start.ArgumentList.Add("exec");
        start.ArgumentList.Add(typeof(OutboxMemberProgram).Assembly.Location);
        start.ArgumentList.Add(OutboxMemberProgram.Command);
        start.ArgumentList.Add(_dir.Path);
        start.ArgumentList.Add(killAt);
        using var child = Process.Start(start) ?? throw new InvalidOperationException("The child process did not start.");
        var killed = false;
        Guid? order = null;
        while (child.StandardOutput.ReadLine() is { } line)
        {
            output.WriteLine("child: " + line);
            if (line.StartsWith("order ", StringComparison.Ordinal))
                order = Guid.Parse(line["order ".Length..]);
            if (line == "at " + killAt)
            {
                child.Kill(entireProcessTree: true);
                killed = true;
            }
        }

        Assert.True(child.WaitForExit(TimeSpan.FromMinutes(2)), "the child process did not exit");
        Assert.True(killed, child.StandardError.ReadToEnd());
        return order ?? throw new InvalidOperationException("The child did not print its order.");
    }

    private static string DotnetHost()
    {
        var host = Environment.GetEnvironmentVariable("DOTNET_HOST_PATH");
        if (!string.IsNullOrEmpty(host) && File.Exists(host))
            return host;
        var root = Path.GetFullPath(Path.Combine(RuntimeEnvironment.GetRuntimeDirectory(), "..", "..", ".."));
        return Path.Combine(root, OperatingSystem.IsWindows() ? "dotnet.exe" : "dotnet");
    }
}

/// <summary>
/// The child process of the outbox kill tests: <c>outbox-member &lt;contentRoot&gt; &lt;point&gt;</c>. It starts the producer
/// (no consumer), places an order of 7 with its event and prints "order &lt;id&gt;"; the dispatcher's probe prints
/// "at before-publish" before the publish and "at after-publish" once the broker has the event (before the row is
/// deleted), and blocks at the named one, where the parent kills it.
/// </summary>
internal static class OutboxMemberProgram
{
    public const string Command = "outbox-member";

    public static async Task<int> RunAsync(string contentRoot, string killAt)
    {
        var probe = new RecordingProbe
        {
            BeforePublish = async (_, ct) =>
            {
                Reached(OutboxKillTests.BeforePublish);
                if (killAt == OutboxKillTests.BeforePublish)
                    await Task.Delay(Timeout.Infinite, ct);
            },
            AfterPublish = _ =>
            {
                Reached(OutboxKillTests.AfterPublish);
                if (killAt == OutboxKillTests.AfterPublish)
                    Thread.Sleep(Timeout.Infinite);
            },
        };
        await using var host = await EventsHost.StartAsync(new EventsHostOptions { ContentRoot = contentRoot, Consumer = false, Probe = probe });
        var order = Guid.CreateVersion7();
        Console.Out.WriteLine("order " + order);
        Console.Out.Flush();
        await host.PlaceOrderAsync(order, "SKU-KILL", 7);
        await Task.Delay(TimeSpan.FromMinutes(1));
        await Console.Error.WriteLineAsync($"the child reached the end without stopping at {killAt}");
        return 1;
    }

    private static void Reached(string point)
    {
        Console.Out.WriteLine("at " + point);
        Console.Out.Flush();
    }
}
