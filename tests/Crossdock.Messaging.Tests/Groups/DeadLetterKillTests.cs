using System.Diagnostics;
using System.Globalization;
using System.Runtime.InteropServices;
using System.Text;
using Crossdock.Messaging.Groups;
using Crossdock.Messaging.Groups.DeadLetters;
using Crossdock.Messaging.Groups.Retries;
using Microsoft.EntityFrameworkCore;
using Xunit.Abstractions;
using static Crossdock.Messaging.Tests.Groups.DeadLetterTestKit;
using static Crossdock.Messaging.Tests.TopicTestKit;

namespace Crossdock.Messaging.Tests.Groups;

/// <summary>
/// The kill tests of MSG 5: a child process runs the broker and a member and is killed while it gives a message up (mid
/// retry, between the dead-letter append and the source ack), or while it acks a redriven letter (mid redrive). A broker
/// restarted on the same files loses nothing and duplicates nothing: one letter, each message processed once, in key order.
/// </summary>
public sealed class DeadLetterKillTests(ITestOutputHelper output) : IDisposable
{
    public const string Topic = "kill-orders";
    public const string Group = "kill-pickers";
    private const int OtherKeys = 50;
    private const int PerKey = 4;
    private readonly TempDirectory _dir = new();

    public void Dispose() => _dir.Dispose();

    private MessagingTestHostOptions Options => new() { BackgroundServices = false, ContentRoot = _dir.Path };

    private async Task SetupAsync(int maxAttempts)
    {
        await using var setup = await MessagingTestHost.StartAsync(Options);
        await setup.CreateTopicAsync(Topic, 2);
        await setup.CreateGroupAsync(Group, topics: [Topic]);
        var policy = await setup.GroupAsync(c => c.HandleAsync(new SetRetryPolicy(Group, new SubscriptionTarget.Topic(Topic), RetryPolicy.Default with { MaxAttempts = maxAttempts })));
        Assert.True(policy.IsSuccess);
        await setup.PublishAsync(Topic, [.. Enumerable.Range(0, PerKey).SelectMany(seq => Enumerable.Range(0, OtherKeys + 1).Select(k => Message(k, seq)))]);
    }

    [Theory]
    [InlineData(1)]
    [InlineData(2)]
    [InlineData(3)]
    public async Task A_member_killed_while_a_message_is_given_up_leaves_exactly_one_letter_and_no_message_lost_or_duplicated(int run)
    {
        await SetupAsync(maxAttempts: 5);
        var acked = RunChild(DeadLetterMemberProgram.GiveUp, "giving-up");
        output.WriteLine($"run {run}: the killed member had acked {acked.Count} messages");

        await using var host = await MessagingTestHost.StartAsync(Options);
        var member = await host.JoinAsync(Group);
        var processed = new List<GroupDelivery>();
        var failed = new List<GroupDelivery>();
        for (var round = 0; round < 200; round++)
        {
            var batch = member.PollOk();
            if (batch.Count == 0 && await host.Get<DeadLetterQueues>().FindAsync(member.GroupId, (await host.TopicAsync(Topic)).Id) is { } dlq && DeadLetterQueues.Read(dlq).Any())
                break;
            foreach (var delivery in batch)
            {
                if (delivery.KeyText() == Key(0) && delivery.Redrive is null && delivery.Text() == Key(0) + ":0")
                {
                    failed.Add(delivery);
                    await member.NackAsync(delivery, TimeSpan.Zero, "cannot parse"); // the attempts the child did not finish
                }
                else
                {
                    processed.Add(delivery);
                    await member.AckOkAsync([delivery]);
                }
            }
        }

        var letter = Assert.Single(await host.DlqOkAsync(c => c.HandleAsync(new ListDeadLetters(Group, DeadLetterTarget.Topic(Topic)))));
        Assert.Equal((5, Key(0) + ":0"), (letter.Attempts, Encoding.UTF8.GetString(letter.Original.Value!)));
        Assert.All(failed, f => Assert.InRange(f.Attempt, 1, 5));
        await using (var scope = host.Scope())
            Assert.Equal(1, await scope.Db().DeadLetterRecords.CountAsync());

        var processedPositions = processed.Select(d => (d.PartitionId, d.Offset)).ToList();
        Assert.Equal(processedPositions.Count, processedPositions.Distinct().Count()); // nothing twice
        Assert.Empty(processedPositions.Intersect(acked)); // nothing the killed member acked
        Assert.Equal(OtherKeys * PerKey, processed.Count + acked.Count); // every other message, once
        Assert.DoesNotContain(processed, d => d.KeyText() == Key(0)); // key 0 is parked

        await host.DlqOkAsync(c => c.HandleAsync(new RedriveDeadLetters(Group, DeadLetterTarget.Topic(Topic), DeadLetterFilter.All)));
        Assert.Equal([.. Enumerable.Range(0, PerKey).Select(s => Key(0) + ":" + s.ToString(CultureInfo.InvariantCulture))], (await member.DrainAsync()).Select(d => d.Text()));
    }

    [Theory]
    [InlineData(1)]
    [InlineData(2)]
    [InlineData(3)]
    public async Task A_member_killed_while_it_acks_a_redriven_letter_processes_the_key_in_order_once_after_the_restart(int run)
    {
        await SetupAsync(maxAttempts: 1);
        await using (var host = await MessagingTestHost.StartAsync(Options))
        {
            var member = await host.JoinAsync(Group);
            for (var round = 0; round < 20; round++)
            {
                foreach (var delivery in member.PollOk())
                {
                    if (delivery.KeyText() == Key(0))
                        await member.NackAsync(delivery, TimeSpan.Zero, "cannot parse");
                    else
                        await member.AckOkAsync([delivery]);
                }
            }

            Assert.Single(await host.DlqOkAsync(c => c.HandleAsync(new ListDeadLetters(Group, DeadLetterTarget.Topic(Topic)))));
            member.Leave();
        }

        RunChild(DeadLetterMemberProgram.Redrive, "acking-letter");

        await using var restarted = await MessagingTestHost.StartAsync(Options);
        var again = await restarted.JoinAsync(Group);
        var after = await again.DrainAsync();

        Assert.All(after, d => Assert.Equal(Key(0), d.KeyText()));
        var sequences = after.Select(d => Parse(d.Message).Sequence).ToList();
        Assert.Equal(sequences.Order(), sequences); // in order
        // Once each: the letter again if its ack did not survive the kill, else only the held messages.
        Assert.Contains(sequences.First(), new[] { 0, 1 });
        Assert.Equal([.. Enumerable.Range(sequences.First(), PerKey - sequences.First())], sequences);
        output.WriteLine($"run {run}: after the restart the key resumed at sequence {sequences.First()}");
        var letter = Assert.Single(await restarted.DlqOkAsync(c => c.HandleAsync(new ListDeadLetters(Group, DeadLetterTarget.Topic(Topic), IncludeResolved: true))));
        Assert.Equal(DeadLetterStatus.Resolved, letter.Status);
        await using var scope = restarted.Scope();
        Assert.Equal(1, await scope.Db().RedriveCompletions.CountAsync()); // completed once, whichever side of the kill
    }

    /// <summary>Runs the child until it prints <paramref name="killAt"/>, kills it there, and returns the positions it confirmed acking.</summary>
    private HashSet<(Guid, long)> RunChild(string phase, string killAt)
    {
        var acked = new HashSet<(Guid, long)>();
        using var child = Start(phase);
        var killed = false;
        while (child.StandardOutput.ReadLine() is { } line)
        {
            if (line == killAt)
            {
                child.Kill(entireProcessTree: true);
                killed = true;
                continue; // read what the child printed before it died
            }

            var parts = line.Split(' ');
            if (parts[0] == "ack")
                acked.Add((Guid.Parse(parts[1]), long.Parse(parts[2], CultureInfo.InvariantCulture)));
        }

        Assert.True(child.WaitForExit(TimeSpan.FromMinutes(2)), "the member process did not exit");
        Assert.True(killed, child.StandardError.ReadToEnd());
        return acked;
    }

    private Process Start(string phase)
    {
        var start = new ProcessStartInfo(DotnetHost())
        {
            RedirectStandardOutput = true,
            RedirectStandardError = true,
            UseShellExecute = false,
        };
        start.ArgumentList.Add("exec");
        start.ArgumentList.Add(typeof(DeadLetterMemberProgram).Assembly.Location);
        start.ArgumentList.Add(DeadLetterMemberProgram.Command);
        start.ArgumentList.Add(_dir.Path);
        start.ArgumentList.Add(phase);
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
/// The child process of the dead-letter kill tests: <c>dead-letter-member &lt;contentRoot&gt; &lt;phase&gt;</c>. It prints
/// "ack &lt;partition&gt; &lt;offset&gt;" once each ack has returned.
/// <list type="bullet">
/// <item><c>give-up</c>: acks every message but key 0's first, which it nacks (no delay) until its last attempt; it prints
/// "giving-up" just before the nack that gives it up, and is killed there.</item>
/// <item><c>redrive</c>: redrives every letter, polls the redriven letter, prints "acking-letter" and acks it; it is killed
/// there.</item>
/// </list>
/// </summary>
internal static class DeadLetterMemberProgram
{
    public const string Command = "dead-letter-member";
    public const string GiveUp = "give-up";
    public const string Redrive = "redrive";

    public static async Task<int> RunAsync(string contentRoot, string phase)
    {
        var output = Console.Out;
        await using var host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { BackgroundServices = false, ContentRoot = contentRoot });
        var joined = await host.Get<GroupCoordinator>().JoinAsync(DeadLetterKillTests.Group);
        if (joined.IsFailure)
        {
            await Console.Error.WriteLineAsync(joined.Error.Message);
            return 1;
        }

        var member = joined.Value;
        if (phase == Redrive)
        {
            await using (var scope = host.Scope(DeadLetterTestKit.Operator))
            {
                var redriven = await scope.Get<DeadLetterCommands>().HandleAsync(new RedriveDeadLetters(DeadLetterKillTests.Group, DeadLetterTarget.Topic(DeadLetterKillTests.Topic), DeadLetterFilter.All));
                if (redriven.IsFailure)
                {
                    await Console.Error.WriteLineAsync(redriven.Error.Message);
                    return 1;
                }
            }

            var letter = member.Poll(10).Value.Single(d => d.Redrive is not null);
            output.WriteLine("acking-letter");
            output.Flush();
            await member.AckAsync(letter);
            await Task.Delay(Timeout.Infinite);
            return 0;
        }

        while (true)
        {
            foreach (var delivery in member.Poll(10_000).Value.OrderBy(d => d.KeyText() == Key(0) ? 1 : 0)) // key 0 last: nothing runs after the give-up
            {
                if (delivery.KeyText() == Key(0) && Parse(delivery.Message).Sequence == 0)
                {
                    if (delivery.Attempt == RetryPolicy.Default.MaxAttempts)
                    {
                        output.WriteLine("giving-up");
                        output.Flush();
                    }

                    await member.NackAsync(delivery, TimeSpan.Zero, "cannot parse");
                    continue;
                }

                var acked = await member.AckAsync(delivery);
                if (acked.IsFailure)
                {
                    await Console.Error.WriteLineAsync(acked.Error.Message);
                    return 1;
                }

                output.WriteLine(string.Create(CultureInfo.InvariantCulture, $"ack {delivery.PartitionId} {delivery.Offset}"));
                output.Flush();
            }
        }
    }
}
