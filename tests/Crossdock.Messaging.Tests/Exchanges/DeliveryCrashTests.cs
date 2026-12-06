using System.Diagnostics;
using System.Globalization;
using System.Runtime.InteropServices;
using System.Text;
using Crossdock.Messaging.Exchanges;
using Xunit.Abstractions;

namespace Crossdock.Messaging.Tests.Exchanges;

/// <summary>
/// The kill test of store-once delivery: a child process publishes numbered messages to a fanout exchange bound to eight
/// queues, and is killed at random moments (mid-fan-out most of the time) and restarted. In the end every message in the
/// exchange log is in every queue exactly once, in order, and every acknowledged message is there: no partial fan-out, no
/// duplicate, nothing lost.
/// </summary>
public sealed class DeliveryCrashTests(ITestOutputHelper output) : IDisposable
{
    public const int QueueCount = 8;
    private const int Total = 8_000;
    private const int Kills = 6;
    private readonly TempDirectory _dir = new();

    public void Dispose() => _dir.Dispose();

    [Fact]
    public async Task Fan_out_is_all_or_nothing_across_random_kills_of_the_publisher_process()
    {
        var random = new Random(158);
        var lastAcknowledged = -1L;
        var rewritten = 0;
        for (var run = 0; ; run++)
        {
            var killAfterAcks = run < Kills ? random.Next(50, 1200) : int.MaxValue;
            using var child = Start();
            var acks = 0;
            var done = false;
            var started = false;
            while (child.StandardOutput.ReadLine() is { } line)
            {
                var parts = line.Split(' ');
                switch (parts[0])
                {
                    case "start":
                        started = true;
                        var next = long.Parse(parts[1], CultureInfo.InvariantCulture);
                        rewritten += int.Parse(parts[2], CultureInfo.InvariantCulture);
                        output.WriteLine($"run {run}: start at message {next}, recovery rewrote {parts[2]} pointers");
                        Assert.True(next > lastAcknowledged, $"run {run} starts at {next}, but {lastAcknowledged} was acknowledged");
                        break;
                    case "ack":
                        lastAcknowledged = Math.Max(lastAcknowledged, long.Parse(parts[1], CultureInfo.InvariantCulture));
                        if (++acks == killAfterAcks)
                            child.Kill(entireProcessTree: true);
                        break;
                    case "done":
                        done = true;
                        break;
                }
            }

            Assert.True(child.WaitForExit(TimeSpan.FromMinutes(2)), "the publisher did not exit");
            Assert.True(started, $"run {run} never started: {child.StandardError.ReadToEnd()}");
            if (done)
            {
                Assert.Equal(0, child.ExitCode);
                break;
            }

            Assert.True(run < Kills, $"run {run} ended without being killed: exit {child.ExitCode} {child.StandardError.ReadToEnd()}");
        }

        output.WriteLine($"recovery rewrote {rewritten} pointers in total");
        Assert.Equal(Total - 1, lastAcknowledged);

        await using var host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { BackgroundServices = false, ContentRoot = _dir.Path });
        var expected = Enumerable.Range(0, Total).Select(ExchangeWriterProgram.Value).ToList();
        for (var q = 0; q < QueueCount; q++)
        {
            var values = await host.ValuesAsync(ExchangeWriterProgram.QueueName(q));
            Assert.Equal(expected.Count, values.Count);
            Assert.True(expected.SequenceEqual(values), $"queue {q} differs from the exchange log");
        }

        var exchangeMessages = (await host.Get<Broker.MessageBroker>().OpenReaderAsync(ExchangeNames.ExchangeTopic(ExchangeWriterProgram.Exchange)))!.Poll(100_000);
        Assert.Equal(expected, exchangeMessages.Select(r => Encoding.UTF8.GetString(r.Record.Value!)));
    }

    private Process Start()
    {
        var start = new ProcessStartInfo(DotnetHost())
        {
            RedirectStandardOutput = true,
            RedirectStandardError = true,
            UseShellExecute = false,
        };
        start.ArgumentList.Add("exec");
        start.ArgumentList.Add(typeof(ExchangeWriterProgram).Assembly.Location);
        start.ArgumentList.Add(ExchangeWriterProgram.Command);
        start.ArgumentList.Add(_dir.Path);
        start.ArgumentList.Add(Total.ToString(CultureInfo.InvariantCulture));
        return Process.Start(start) ?? throw new InvalidOperationException("The publisher process did not start.");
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
/// The child process of the delivery kill test: <c>exchange-writer &lt;contentRoot&gt; &lt;total&gt;</c>. It starts the module on
/// the directory (running recovery), declares the exchange, queues and bindings (idempotent), prints "start &lt;next&gt;
/// &lt;pointersRewritten&gt;", then publishes messages from where the exchange log ends, printing "ack &lt;n&gt;" after each
/// publish returns, and "done" when it reaches the total.
/// </summary>
internal static class ExchangeWriterProgram
{
    public const string Command = "exchange-writer";
    public const string Exchange = "crash";

    public static string QueueName(int i) => "q" + i.ToString(CultureInfo.InvariantCulture);

    public static string Value(int i) => "message-" + i.ToString("D6", CultureInfo.InvariantCulture);

    public static async Task<int> RunAsync(string contentRoot, int total)
    {
        var output = Console.Out;
        await using var host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { BackgroundServices = false, ContentRoot = contentRoot });
        await host.ExchangeAsync(c => c.HandleAsync(new DeclareExchange(Exchange, ExchangeType.Fanout, Config: TestConfigs.Small(segmentBytes: 256 * 1024))));
        for (var q = 0; q < DeliveryCrashTests.QueueCount; q++)
        {
            await host.ExchangeAsync(c => c.HandleAsync(new DeclareQueue(QueueName(q), Config: TestConfigs.Small())));
            await host.ExchangeAsync(c => c.HandleAsync(new Bind(Exchange, new BindingDestination.ToQueue(QueueName(q)), new BindingRule.Fanout())));
        }

        var broker = host.Get<ExchangeBroker>();
        var rewritten = broker.Recoveries.Sum(r => r.PointersRewritten);
        var log = (await host.TopicAsync(ExchangeNames.ExchangeTopic(Exchange))).Handles.Single().Log!;
        var next = (int)(log.LogEndOffset / 3);
        output.WriteLine(string.Create(CultureInfo.InvariantCulture, $"start {next} {rewritten}"));
        output.Flush();

        for (var i = next; i < total; i++)
        {
            var result = await broker.PublishAsync(new PublishToExchange(Exchange, "", ExchangeTestKit.Message(Value(i), "k" + i.ToString(CultureInfo.InvariantCulture))));
            if (result.IsFailure)
            {
                await Console.Error.WriteLineAsync(result.Error.Message);
                return 1;
            }

            output.WriteLine(string.Create(CultureInfo.InvariantCulture, $"ack {i}"));
            output.Flush();
        }

        output.WriteLine("done");
        output.Flush();
        return 0;
    }
}
