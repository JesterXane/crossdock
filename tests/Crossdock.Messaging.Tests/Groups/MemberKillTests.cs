using System.Diagnostics;
using System.Globalization;
using System.Runtime.InteropServices;
using Crossdock.Messaging.Groups;
using Xunit.Abstractions;
using static Crossdock.Messaging.Tests.TopicTestKit;

namespace Crossdock.Messaging.Tests.Groups;

/// <summary>
/// The kill test of consumer groups: a child process runs the broker and a group member, leases a batch, acks part of it
/// (with holes) and is killed mid-batch. A restarted broker redelivers exactly the unacked messages of that batch to another
/// member, and no acked message.
/// </summary>
public sealed class MemberKillTests(ITestOutputHelper output) : IDisposable
{
    public const string Topic = "kill-orders";
    public const string Group = "kill-pickers";
    private const int Total = 600;
    private readonly TempDirectory _dir = new();

    public void Dispose() => _dir.Dispose();

    [Fact]
    public async Task A_member_killed_mid_batch_has_exactly_its_unacked_messages_redelivered_to_another_member()
    {
        await using (var setup = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { BackgroundServices = false, ContentRoot = _dir.Path }))
        {
            await setup.CreateTopicAsync(Topic, 3);
            await setup.CreateGroupAsync(Group, topics: [Topic]);
            await setup.PublishAsync(Topic, [.. Enumerable.Range(0, Total).Select(i => Message(i, 0))]);
        }

        var delivered = new HashSet<(Guid, long)>();
        var acked = new HashSet<(Guid, long)>();
        using (var child = Start())
        {
            while (child.StandardOutput.ReadLine() is { } line)
            {
                var parts = line.Split(' ');
                if (parts[0] == "waiting")
                {
                    child.Kill(entireProcessTree: true); // mid-batch: the rest of the batch is still leased
                    break;
                }

                var position = (Guid.Parse(parts[1]), long.Parse(parts[2], CultureInfo.InvariantCulture));
                (parts[0] == "delivered" ? delivered : acked).Add(position);
            }

            Assert.True(child.WaitForExit(TimeSpan.FromMinutes(2)), "the member process did not exit");
            Assert.True(delivered.Count > 0, child.StandardError.ReadToEnd());
        }

        output.WriteLine($"the killed member had {delivered.Count} messages leased and had acked {acked.Count}");
        Assert.Equal(Total, delivered.Count);
        Assert.InRange(acked.Count, 1, Total - 1);

        await using var host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { BackgroundServices = false, ContentRoot = _dir.Path });
        var other = await host.JoinAsync(Group);
        var redelivered = (await other.DrainAsync()).Select(d => (d.PartitionId, d.Offset)).ToList();

        Assert.Equal(redelivered.Count, redelivered.Distinct().Count());
        Assert.Equal(delivered.Except(acked).Order(), redelivered.Order());
        Assert.Empty(redelivered.Intersect(acked));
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
        start.ArgumentList.Add(typeof(GroupMemberProgram).Assembly.Location);
        start.ArgumentList.Add(GroupMemberProgram.Command);
        start.ArgumentList.Add(_dir.Path);
        return Process.Start(start) ?? throw new InvalidOperationException("The member process did not start.");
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
/// The child process of the member kill test: <c>group-member &lt;contentRoot&gt;</c>. It starts the module on the directory,
/// joins the group, leases one batch (printing "delivered &lt;partition&gt; &lt;offset&gt;" for each), acks every message whose
/// offset is not a multiple of 3 one by one (printing "ack &lt;partition&gt; &lt;offset&gt;" once each ack has returned), then
/// prints "waiting" and waits to be killed.
/// </summary>
internal static class GroupMemberProgram
{
    public const string Command = "group-member";

    public static async Task<int> RunAsync(string contentRoot)
    {
        var output = Console.Out;
        await using var host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { BackgroundServices = false, ContentRoot = contentRoot });
        var joined = await host.Get<GroupCoordinator>().JoinAsync(MemberKillTests.Group);
        if (joined.IsFailure)
        {
            await Console.Error.WriteLineAsync(joined.Error.Message);
            return 1;
        }

        var member = joined.Value;
        var batch = member.Poll(10_000).Value;
        foreach (var delivery in batch)
            output.WriteLine(string.Create(CultureInfo.InvariantCulture, $"delivered {delivery.PartitionId} {delivery.Offset}"));
        output.Flush();

        foreach (var delivery in batch.Where(d => d.Offset % 3 != 0))
        {
            var result = await member.AckAsync(delivery);
            if (result.IsFailure)
            {
                await Console.Error.WriteLineAsync(result.Error.Message);
                return 1;
            }

            output.WriteLine(string.Create(CultureInfo.InvariantCulture, $"ack {delivery.PartitionId} {delivery.Offset}"));
            output.Flush();
        }

        output.WriteLine("waiting");
        output.Flush();
        await Task.Delay(Timeout.Infinite);
        return 0;
    }
}
