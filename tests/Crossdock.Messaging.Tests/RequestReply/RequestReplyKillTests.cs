using System.Diagnostics;
using System.Runtime.InteropServices;
using Crossdock.Wire.Events;
using Crossdock.Wire.Requests;
using Crossdock.Messaging.Broker;
using Crossdock.Messaging.Data.Entities;
using Crossdock.Messaging.RequestReply;
using Crossdock.Messaging.Tests.Groups;
using Crossdock.Messaging.Tests.Scheduling;
using Microsoft.Extensions.DependencyInjection;
using Microsoft.Extensions.DependencyInjection.Extensions;
using Microsoft.Extensions.Time.Testing;
using Xunit.Abstractions;
using static Crossdock.Messaging.Tests.RequestReply.RequestReplyTestKit;

namespace Crossdock.Messaging.Tests.RequestReply;

/// <summary>
/// The kill tests of MSG 8: a child process cancels a request, creates an inbox, or appends a reply, and is killed right
/// after the step is on disk. A broker restarted on the same files still skips the cancelled request (and has its audit
/// row), cleans up the inbox nobody comes back for, and keeps the reply (recorded when its inbox expires).
/// </summary>
public sealed class RequestReplyKillTests(ITestOutputHelper output) : IDisposable
{
    public const string Topic = "kill-price-requests";
    public const string Group = "kill-pricing";
    public const string Instance = "kill-web";
    private readonly TempDirectory _dir = new();

    public void Dispose() => _dir.Dispose();

    private MessagingTestHostOptions Options(TimeProvider? time = null) => new() { BackgroundServices = false, ContentRoot = _dir.Path, Time = time };

    [Fact]
    public async Task A_broker_killed_after_logging_a_cancel_still_skips_the_request_and_records_who_cancelled_it()
    {
        await SetUpAsync();
        RunChild(IRequestReplyProbe.CancelLogged);

        await using var host = await MessagingTestHost.StartAsync(Options());
        await host.Rpc().EnsureStartedAsync();
        Assert.Equal(1, host.Rpc().Cancellations.Count);
        var responder = await host.JoinAsync(Group);
        Assert.Empty(responder.PollOk()); // never delivered
        var skip = Assert.Single(await host.SkipsAsync());
        var end = Assert.Single(await host.RequestEndsAsync()); // the row the kill prevented is written from the cancel log
        Assert.Equal((RequestCodes.Cancelled, Caller, skip.CorrelationId), (end.EndCode, end.Actor, end.CorrelationId));
        output.WriteLine($"killed at {IRequestReplyProbe.CancelLogged}: skipped {skip.CorrelationId}, CANCELLED by {end.Actor}");
    }

    [Fact]
    public async Task A_broker_killed_after_creating_an_inbox_expires_the_inbox_nobody_comes_back_for()
    {
        await SetUpAsync();
        RunChild(IRequestReplyProbe.InboxCreated);

        var time = new FakeTimeProvider(TimeProvider.System.GetUtcNow());
        await using var host = await MessagingTestHost.StartAsync(Options(time));
        await host.Rpc().EnsureStartedAsync();
        var inbox = Assert.Single(host.Rpc().Inboxes); // created, then the kill: the request was never published
        Assert.Null(inbox.Owner);
        Assert.Empty((await host.TopicAsync(Topic)).Records());

        time.Advance(RequestReplyOptions.DefaultInboxSessionTimeout);
        await host.Rpc().TickAsync();
        Assert.Empty(await host.InboxRowsAsync());
        Assert.Null(await host.Get<MessageBroker>().GetTopicAsync(InboxNames.Topic(inbox.Id)));
        Assert.Empty(await host.LateRepliesAsync());
        output.WriteLine($"killed at {IRequestReplyProbe.InboxCreated}: inbox {inbox.Id} expired after the restart");
    }

    [Fact]
    public async Task A_broker_killed_after_appending_a_reply_keeps_it_and_records_it_when_the_inbox_expires()
    {
        await SetUpAsync();
        RunChild(IRequestReplyProbe.ReplyAppended);

        var time = new FakeTimeProvider(TimeProvider.System.GetUtcNow());
        await using var host = await MessagingTestHost.StartAsync(Options(time));
        await host.Rpc().EnsureStartedAsync();
        var inbox = Assert.Single(host.Rpc().Inboxes);
        var stored = (await host.TopicAsync(InboxNames.Topic(inbox.Id))).Records();
        var correlation = RpcHeaders.ReplyOf(Assert.Single(stored).Headers)!.Value.CorrelationId; // the reply survived the kill

        // The request was not acked before the kill, so it is delivered again and answered again (at least once).
        var responder = await host.JoinAsync(Group);
        await host.AnswerAsync(responder, responder.PollOk(), "after-restart");
        time.Advance(RequestReplyOptions.DefaultInboxSessionTimeout);
        await host.Rpc().TickAsync();

        var late = await host.LateRepliesAsync();
        Assert.Equal(
            [(correlation, RequestCodes.InboxExpired, 0L), (correlation, RequestCodes.InboxExpired, 1L)],
            late.Select(l => (l.Row.CorrelationId, l.Row.ReasonCode, l.Position!.InboxOffset)));
        output.WriteLine($"killed at {IRequestReplyProbe.ReplyAppended}: both replies recorded INBOX_EXPIRED");
    }

    private async Task SetUpAsync()
    {
        await using var setup = await MessagingTestHost.StartAsync(Options());
        await setup.CreateTopicAsync(Topic, 1);
        await setup.CreateGroupAsync(Group, topics: [Topic]);
    }

    /// <summary>Runs the child until it prints "at &lt;killAt&gt;", and kills it there.</summary>
    private void RunChild(string killAt)
    {
        var start = new ProcessStartInfo(DotnetHost()) { RedirectStandardOutput = true, RedirectStandardError = true, UseShellExecute = false };
        start.ArgumentList.Add("exec");
        start.ArgumentList.Add(typeof(RequestReplyMemberProgram).Assembly.Location);
        start.ArgumentList.Add(RequestReplyMemberProgram.Command);
        start.ArgumentList.Add(_dir.Path);
        start.ArgumentList.Add(killAt);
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
/// The child process of the request/reply kill tests: <c>rpc-member &lt;contentRoot&gt; &lt;point&gt;</c>. It attaches a
/// requester instance, sends a request (5 minutes' timeout), and then cancels it (<c>cancel-logged</c>) or lets a responder
/// answer it (<c>reply-appended</c>), with a probe that prints "at &lt;point&gt;" at each step and stops at the named one,
/// where the parent kills it. At <c>inbox-created</c> it stops inside the first send.
/// </summary>
internal static class RequestReplyMemberProgram
{
    public const string Command = "rpc-member";

    public static async Task<int> RunAsync(string contentRoot, string killAt)
    {
        await using var host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions
        {
            BackgroundServices = false,
            ContentRoot = contentRoot,
            Services = services => services.Replace(ServiceDescriptor.Singleton<IRequestReplyProbe>(new StoppingProbe(killAt))),
        });

        var web = await host.AttachAsync(RequestReplyKillTests.Instance);
        var pending = await web.AskAsync(new RequestTarget.Topic(RequestReplyKillTests.Topic), "SKU-0001", TimeSpan.FromMinutes(5));
        if (killAt == IRequestReplyProbe.CancelLogged)
        {
            await pending.CancelAsync();
        }
        else
        {
            var responder = await host.JoinAsync(RequestReplyKillTests.Group);
            using var incoming = await host.OpenAsync(responder, Assert.Single(responder.PollOk()));
            await incoming.ReplyAsync(QuoteFor(incoming.Request, "before-kill"));
        }

        await Console.Error.WriteLineAsync($"the child reached the end without stopping at {killAt}");
        return 1;
    }

    private sealed class StoppingProbe(string killAt) : IRequestReplyProbe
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
