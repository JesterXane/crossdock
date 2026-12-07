using System.Diagnostics;
using System.Runtime.InteropServices;
using Crossdock.Messaging.Data.Entities;
using Crossdock.Messaging.Groups;
using Crossdock.Messaging.Groups.Offsets;
using Crossdock.Messaging.Groups.Replay;
using Crossdock.Messaging.Groups.Shadows;
using Microsoft.EntityFrameworkCore;
using Microsoft.Extensions.DependencyInjection;
using Microsoft.Extensions.DependencyInjection.Extensions;
using Xunit.Abstractions;
using static Crossdock.Messaging.Tests.TopicTestKit;

namespace Crossdock.Messaging.Tests.Groups;

/// <summary>
/// The kill tests of MSG 6: a child process runs a rewind or a promotion and is killed at each of its steps (before the
/// switch, after the switch, after the audit or database step). A broker restarted on the same files finds the operation
/// either finished (audit included) or never started, and nothing lost or processed twice.
/// </summary>
public sealed class ReplayKillTests(ITestOutputHelper output) : IDisposable
{
    public const string Topic = "kill-orders";
    public const string Live = "kill-pickers";
    public const string Shadow = "kill-pickers-v2";
    private const int Messages = 40;
    private readonly TempDirectory _dir = new();

    public void Dispose() => _dir.Dispose();

    private MessagingTestHostOptions Options => new() { BackgroundServices = false, ContentRoot = _dir.Path };

    [Theory]
    [InlineData(IReplayProbe.RewindDecided, false)]
    [InlineData(IReplayProbe.RewindWritten, true)]
    [InlineData(IReplayProbe.RewindAudited, true)]
    public async Task A_broker_killed_mid_rewind_finds_it_finished_with_its_audit_or_never_started(string killAt, bool happened)
    {
        await using (var setup = await MessagingTestHost.StartAsync(Options))
        {
            await setup.CreateTopicAsync(Topic, 2);
            await setup.CreateGroupAsync(Live, topics: [Topic]);
            await setup.PublishAsync(Topic, [.. Enumerable.Range(0, Messages).Select(k => Message(k, 0))]);
            var member = await setup.JoinAsync(Live);
            Assert.Equal(Messages, (await member.DrainAsync()).Count);
            member.Leave();
        }

        RunChild(ReplayMemberProgram.Rewind, killAt);

        await using var host = await MessagingTestHost.StartAsync(Options);
        await host.Get<GroupCoordinator>().StartPendingAsync();
        var again = await (await host.JoinAsync(Live)).DrainAsync();

        Assert.Equal(happened ? Messages : 0, again.Count);
        Assert.Equal(again.Count, again.Select(d => (d.PartitionId, d.Offset)).Distinct().Count()); // once each
        var actions = await host.GroupActionsAsync();
        Assert.Equal(happened ? 1 : 0, actions.Count(a => a.ActionCode == ReplayCodes.Rewound)); // the audit matches what happened
        Assert.Equal(happened ? 2 : 0, await host.DbAsync(db => db.RewindPartitions.CountAsync()));
        Assert.Empty(host.Get<GroupCoordinator>().Offsets.Markers(OffsetRecord.RewindPendingType));
        output.WriteLine($"killed at {killAt}: {again.Count} messages delivered again");
    }

    [Theory]
    [InlineData(IReplayProbe.PromotionDrained, false)]
    [InlineData(IReplayProbe.PromotionSwitched, true)]
    [InlineData(IReplayProbe.PromotionCommitted, true)]
    public async Task A_broker_killed_mid_promotion_finds_it_finished_or_never_started_with_no_message_lost_or_duplicated(string killAt, bool happened)
    {
        ShadowCreated created;
        var processed = new List<(Guid, long)>();
        await using (var setup = await MessagingTestHost.StartAsync(Options))
        {
            await setup.CreateTopicAsync(Topic, 2);
            await setup.CreateGroupAsync(Live, topics: [Topic]);
            created = await setup.ShadowOkAsync(c => c.HandleAsync(new CreateShadow(Live, Shadow)));
            await setup.PublishAsync(Topic, [.. Enumerable.Range(0, Messages).Select(k => Message(k, 0))]);
            var member = await setup.JoinAsync(Live);
            var half = member.PollOk().OrderBy(d => d.KeyText(), StringComparer.Ordinal).Take(Messages / 2).ToList();
            await member.AckOkAsync(half);
            processed.AddRange(half.Select(d => (d.PartitionId, d.Offset)));
            member.Leave();
        }

        RunChild(ReplayMemberProgram.Promote, killAt);

        await using var host = await MessagingTestHost.StartAsync(Options);
        await host.Get<GroupCoordinator>().StartPendingAsync();
        var rest = await (await host.JoinAsync(Live)).DrainAsync();
        processed.AddRange(rest.Select(d => (d.PartitionId, d.Offset)));

        Assert.Equal(Messages, processed.Count); // every message
        Assert.Equal(Messages, processed.Distinct().Count()); // once
        Assert.Equal(happened ? created.ShadowGroupId : created.LiveGroupId, (await host.Get<GroupRegistry>().FindAsync(Live))!.Id);
        Assert.Equal(happened ? 0 : 1, await host.DbAsync(db => db.ShadowGroups.CountAsync()));
        Assert.Equal(happened ? 1 : 0, await host.DbAsync(db => db.Promotions.CountAsync()));
        Assert.Empty(host.Get<GroupCoordinator>().Offsets.Markers(OffsetRecord.PromotionType));
        output.WriteLine($"killed at {killAt}: the promotion {(happened ? "finished" : "never happened")}");
    }

    /// <summary>Runs the child until it prints "at &lt;killAt&gt;", and kills it there.</summary>
    private void RunChild(string phase, string killAt)
    {
        var start = new ProcessStartInfo(DotnetHost()) { RedirectStandardOutput = true, RedirectStandardError = true, UseShellExecute = false };
        start.ArgumentList.Add("exec");
        start.ArgumentList.Add(typeof(ReplayMemberProgram).Assembly.Location);
        start.ArgumentList.Add(ReplayMemberProgram.Command);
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
/// The child process of the replay kill tests: <c>replay-member &lt;contentRoot&gt; &lt;phase&gt;:&lt;point&gt;</c>. It runs a
/// rewind of the group to earliest (phase <c>rewind</c>) or the promotion of its shadow (phase <c>promote</c>), with a probe
/// that prints "at &lt;point&gt;" at each step and stops at the named one, where the parent kills it.
/// </summary>
internal static class ReplayMemberProgram
{
    public const string Command = "replay-member";
    public const string Rewind = "rewind";
    public const string Promote = "promote";

    public static async Task<int> RunAsync(string contentRoot, string phaseAndPoint)
    {
        var separator = phaseAndPoint.IndexOf(':', StringComparison.Ordinal);
        var phase = phaseAndPoint[..separator];
        var killAt = phaseAndPoint[(separator + 1)..];
        await using var host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions
        {
            BackgroundServices = false,
            ContentRoot = contentRoot,
            Services = services => services.Replace(ServiceDescriptor.Singleton<IReplayProbe>(new StoppingProbe(killAt))),
        });
        await using var scope = host.Scope(ReplayTestKit.Operator);
        if (phase == Rewind)
        {
            var rewound = await scope.Get<ReplayCommands>().HandleAsync(new RewindGroup(ReplayKillTests.Live, new SubscriptionTarget.Topic(ReplayKillTests.Topic), new RewindTo.Earliest()));
            await Console.Error.WriteLineAsync(rewound.IsFailure ? rewound.Error.Message : "the rewind finished without being killed");
            return 1;
        }

        await host.JoinAsync(ReplayKillTests.Live); // the live group runs, so the promotion drains and closes it
        var promoted = await scope.Get<ShadowCommands>().HandleAsync(new PromoteShadow(ReplayKillTests.Shadow, TimeSpan.Zero));
        await Console.Error.WriteLineAsync(promoted.IsFailure ? promoted.Error.Message : "the promotion finished without being killed");
        return 1;
    }

    private sealed class StoppingProbe(string killAt) : IReplayProbe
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
