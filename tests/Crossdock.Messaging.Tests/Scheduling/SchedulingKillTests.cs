using System.Diagnostics;
using System.Runtime.InteropServices;
using Crossdock.Messaging.Data.Entities;
using Crossdock.Messaging.Exchanges;
using Crossdock.Messaging.Scheduling;
using Crossdock.Messaging.Tests.Groups;
using Microsoft.Extensions.DependencyInjection;
using Microsoft.Extensions.DependencyInjection.Extensions;
using Xunit.Abstractions;
using static Crossdock.Messaging.Tests.Scheduling.SchedulingTestKit;

namespace Crossdock.Messaging.Tests.Scheduling;

/// <summary>
/// The kill tests of MSG 7: a child process releases or cancels a scheduled message and is killed at each of its steps.
/// A broker restarted on the same files delivers a released message exactly once (or a cancelled one never), and its audit
/// matches what happened.
/// </summary>
public sealed class SchedulingKillTests(ITestOutputHelper output) : IDisposable
{
    public const string Topic = "kill-shipments";
    public const string Queue = "kill-picks";
    public const string Group = "kill-dock";
    public const string Actor = "ops:kill-test";
    private readonly TempDirectory _dir = new();

    public void Dispose() => _dir.Dispose();

    private MessagingTestHostOptions Options => new() { BackgroundServices = false, ContentRoot = _dir.Path };

    [Theory]
    [InlineData(SchedulingMemberProgram.ReleaseToTopic, ISchedulingProbe.ReleaseIntended, false)]
    [InlineData(SchedulingMemberProgram.ReleaseToTopic, ISchedulingProbe.ReleasePublished, true)]
    [InlineData(SchedulingMemberProgram.ReleaseToQueue, ISchedulingProbe.ReleaseIntended, false)]
    [InlineData(SchedulingMemberProgram.ReleaseToQueue, ISchedulingProbe.ReleasePublished, true)]
    public async Task A_broker_killed_mid_release_delivers_the_message_exactly_once_after_a_restart(string phase, string killAt, bool published)
    {
        await SetUpAsync(toQueue: phase == SchedulingMemberProgram.ReleaseToQueue);

        RunChild(phase, killAt);

        await using var host = await MessagingTestHost.StartAsync(Options);
        await host.SettleAsync();
        var delivered = await (await host.JoinAsync(Group)).DrainAsync();

        var delivery = Assert.Single(delivered); // once: not lost, not twice
        Assert.Equal("ship at once", delivery.Text());
        Assert.Equal(published ? 1 : 0, host.Scheduler().RecoveredFromMarker); // published before the kill: found by its marker
        Assert.Equal(0, host.Scheduler().PendingCount);
        var audit = await host.ScheduleAuditAsync();
        Assert.Equal([(ScheduleCodes.Scheduled, Actor), (ScheduleCodes.Released, MessageScheduler.Actor)], audit.Select(a => (a.Action.ActionCode, a.Action.Actor)));
        var stored = phase == SchedulingMemberProgram.ReleaseToQueue
            ? (await host.TopicAsync(ExchangeNames.QueueTopic(Queue))).Records()
            : (await host.TopicAsync(Topic)).Records();
        Assert.Single(stored);
        output.WriteLine($"killed at {killAt}: delivered once ({(published ? "found by its marker" : "released again")})");
    }

    [Fact]
    public async Task A_broker_killed_mid_cancel_never_delivers_the_message_and_records_who_cancelled_it()
    {
        await SetUpAsync(toQueue: false);

        RunChild(SchedulingMemberProgram.Cancel, ISchedulingProbe.CancelWritten);

        await using var host = await MessagingTestHost.StartAsync(Options);
        var list = await host.ListAsync();
        Assert.Empty(list);
        var audit = await host.ScheduleAuditAsync();
        Assert.Equal([(ScheduleCodes.Scheduled, Actor), (ScheduleCodes.Cancelled, Actor)], audit.Select(a => (a.Action.ActionCode, a.Action.Actor)));
        var info = await host.InspectAsync(audit[0].Action.ScheduleId);
        Assert.Equal((ScheduleState.Cancelled, Actor), (info.State, info.EndedBy));
        await host.SettleAsync();
        Assert.Empty(await (await host.JoinAsync(Group)).DrainAsync());
        Assert.Empty((await host.TopicAsync(Topic)).Records());
    }

    private async Task SetUpAsync(bool toQueue)
    {
        await using var setup = await MessagingTestHost.StartAsync(Options);
        if (toQueue)
        {
            await setup.DeclareQueueAsync(Queue);
            await setup.CreateGroupAsync(Group, queues: [Queue]);
        }
        else
        {
            await setup.CreateTopicAsync(Topic, 1);
            await setup.CreateGroupAsync(Group, topics: [Topic]);
        }
    }

    /// <summary>Runs the child until it prints "at &lt;killAt&gt;", and kills it there.</summary>
    private void RunChild(string phase, string killAt)
    {
        var start = new ProcessStartInfo(DotnetHost()) { RedirectStandardOutput = true, RedirectStandardError = true, UseShellExecute = false };
        start.ArgumentList.Add("exec");
        start.ArgumentList.Add(typeof(SchedulingMemberProgram).Assembly.Location);
        start.ArgumentList.Add(SchedulingMemberProgram.Command);
        start.ArgumentList.Add(_dir.Path);
        start.ArgumentList.Add(phase + ":" + killAt);
        using var child = Process.Start(start) ?? throw new InvalidOperationException("The child process did not start.");
        var killed = false;
        while (child.StandardOutput.ReadLine() is { } line)
        {
            output.WriteLine("child: " + line);
            if (line == "at " + killAt)
            {
                child.Kill(entireProcessTree: true);
                killed = true;
            }
        }

        Assert.True(child.WaitForExit(TimeSpan.FromMinutes(2)), "the child process did not exit");
        Assert.True(killed, child.StandardError.ReadToEnd());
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
/// The child process of the scheduling kill tests: <c>scheduling-member &lt;contentRoot&gt; &lt;phase&gt;:&lt;point&gt;</c>.
/// It schedules a message due at once for the topic (phase <c>release-topic</c>) or the queue (<c>release-queue</c>), or
/// schedules one for tomorrow and cancels it (<c>cancel</c>), with a probe that prints "at &lt;point&gt;" at each step and
/// stops at the named one, where the parent kills it.
/// </summary>
internal static class SchedulingMemberProgram
{
    public const string Command = "scheduling-member";
    public const string ReleaseToTopic = "release-topic";
    public const string ReleaseToQueue = "release-queue";
    public const string Cancel = "cancel";

    public static async Task<int> RunAsync(string contentRoot, string phaseAndPoint)
    {
        var separator = phaseAndPoint.IndexOf(':', StringComparison.Ordinal);
        var phase = phaseAndPoint[..separator];
        var killAt = phaseAndPoint[(separator + 1)..];
        await using var host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions
        {
            BackgroundServices = false,
            ContentRoot = contentRoot,
            Services = services => services.Replace(ServiceDescriptor.Singleton<ISchedulingProbe>(new StoppingProbe(killAt))),
        });

        ScheduleTarget target = phase == ReleaseToQueue ? new ScheduleTarget.Queue(SchedulingKillTests.Queue) : new ScheduleTarget.Topic(SchedulingKillTests.Topic);
        if (phase == Cancel)
        {
            var later = await host.ScheduleAsync(target, Text("ship tomorrow"), new DeliveryTime.After(TimeSpan.FromDays(1)), actor: SchedulingKillTests.Actor);
            var cancelled = await host.CancelAsync(later.ScheduleId, SchedulingKillTests.Actor);
            await Console.Error.WriteLineAsync(cancelled.IsFailure ? cancelled.Error.Message : "the cancel finished without being killed");
            return 1;
        }

        await host.ScheduleAsync(target, Text("ship at once"), new DeliveryTime.After(TimeSpan.Zero), actor: SchedulingKillTests.Actor);
        await Task.Delay(TimeSpan.FromMinutes(1)); // the release runs on its own and stops at the probe
        await Console.Error.WriteLineAsync("the release finished without being killed");
        return 1;
    }

    private sealed class StoppingProbe(string killAt) : ISchedulingProbe
    {
        public async Task ReachedAsync(string point, CancellationToken cancellationToken = default)
        {
            Console.Out.WriteLine("at " + point);
            Console.Out.Flush();
            if (point == killAt)
                await Task.Delay(Timeout.Infinite, cancellationToken);
        }
    }
}
