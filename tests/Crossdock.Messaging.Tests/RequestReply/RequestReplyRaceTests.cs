using Crossdock.Wire.Events;
using Crossdock.Wire.Requests;
using Crossdock.Messaging.Data.Entities;
using Crossdock.Messaging.RequestReply;
using Crossdock.Messaging.Tests.Groups;
using Crossdock.Messaging.Tests.Scheduling;
using Microsoft.Extensions.DependencyInjection;
using Microsoft.Extensions.DependencyInjection.Extensions;
using Microsoft.Extensions.Time.Testing;
using static Crossdock.Messaging.Tests.RequestReply.RequestReplyTestKit;

namespace Crossdock.Messaging.Tests.RequestReply;

/// <summary>
/// MSG 8 races between an inbox's lifecycle and the requests and replies that use it, each forced into its bad order by a
/// probe that holds one step until the test lets it go: a reply racing the inbox's deletion, a send racing its instance's
/// expiry, and the expiry of a kept inbox racing its adoption.
/// </summary>
public sealed class RequestReplyRaceTests : IAsyncLifetime
{
    private static readonly TimeSpan Session = RequestReplyOptions.DefaultInboxSessionTimeout;

    private readonly FakeTimeProvider _time = new(Start);
    private readonly GateProbe _probe = new();
    private MessagingTestHost _host = null!;

    public async Task InitializeAsync()
    {
        _host = await StartAsync(_time, services: s => s.Replace(ServiceDescriptor.Singleton<IRequestReplyProbe>(_probe)));
        await _host.CreateTopicAsync("price-requests", 1);
        await _host.CreateGroupAsync("pricing", topics: ["price-requests"]);
    }

    public async Task DisposeAsync()
    {
        _probe.Open();
        await _host.DisposeAsync();
    }

    private static RequestTarget Target => new RequestTarget.Topic("price-requests");

    [Fact]
    public async Task A_reply_sent_while_its_inbox_is_being_deleted_is_recorded_late_not_lost()
    {
        var responder = await _host.JoinAsync("pricing");
        var web = await _host.AttachAsync("web-1");
        var pending = await web.AskAsync(Target, "SKU-0001", TimeSpan.FromMinutes(5));
        using var incoming = await _host.OpenAsync(responder, Assert.Single(responder.PollOk()));

        _probe.HoldAt(IRequestReplyProbe.InboxDrained);
        var detach = web.DetachAsync(); // stops at the probe: its unread replies are recorded, the topic is not deleted yet
        await _probe.Reached.WaitAsync(TimeSpan.FromSeconds(10));

        // The reply arrives between the inbox's final read and the deletion of its topic. It must not be appended there.
        var sent = (await incoming.ReplyAsync(QuoteFor(incoming.Request, "x"))).Ok();
        _probe.Open();
        await detach.WaitAsync(TimeSpan.FromSeconds(10));

        Assert.Equal(ReplySent.InboxGone, sent);
        Assert.Equal(RequestErrorCode.Stopped, (await pending.Reply).Err().Code);
        var late = Assert.Single(await _host.LateRepliesAsync());
        Assert.Equal((pending.CorrelationId, RequestCodes.InboxExpired, Responder), (late.Row.CorrelationId, late.Row.ReasonCode, late.RepliedBy));
    }

    [Fact]
    public async Task A_send_whose_instance_expires_while_it_creates_the_inbox_fails_with_a_typed_InboxExpired()
    {
        var web = await _host.AttachAsync("web-1");
        _probe.HoldAt(IRequestReplyProbe.InboxCreated);
        var send = web.SendAsync<PriceQuery, PriceQuote>(Target, new PriceQuery("SKU-0001", 1), TimeSpan.FromMinutes(5), Caller);
        await _probe.Reached.WaitAsync(TimeSpan.FromSeconds(10));

        var detach = web.DetachAsync(); // marks the instance expired, then waits for the inbox the send is creating
        while (!web.IsExpired)
            await Task.Delay(TimeSpan.FromMilliseconds(5), TimeProvider.System);
        _probe.Open();

        var sent = await send.WaitAsync(TimeSpan.FromSeconds(10));
        await detach.WaitAsync(TimeSpan.FromSeconds(10));
        Assert.Equal(RequestErrorCode.InboxExpired, sent.Error.Code);
        Assert.Empty((await _host.TopicAsync("price-requests")).Records()); // nothing was published
        Assert.Empty(_host.Rpc().Inboxes);
    }

    [Fact]
    public async Task An_instance_that_heartbeat_or_has_a_caller_waiting_is_not_expired_for_silence()
    {
        var web = await _host.AttachAsync("web-1");
        Assert.False(await _host.Rpc().ExpireAsync(web, graceful: false)); // it attached just now
        Assert.False(web.IsExpired);

        var pending = await web.AskAsync(Target, "SKU-0001", TimeSpan.FromMinutes(5));
        _time.Advance(Session);
        Assert.False(await _host.Rpc().ExpireAsync(web, graceful: false)); // a caller is waiting
        Assert.False(web.IsExpired);
        Assert.False(pending.Reply.IsCompleted);

        Assert.True(await _host.Rpc().ExpireAsync(web, graceful: true)); // detaching ends it whatever the heartbeat
        Assert.True(web.IsExpired);
    }

    [Fact]
    public async Task A_kept_inbox_adopted_after_the_expiry_pass_read_it_is_not_deleted()
    {
        var web = await _host.AttachAsync("web-1");
        await web.AskAsync(Target, "SKU-0001", TimeSpan.FromMinutes(5));
        await _host.StopAsync();
        await using var restarted = await StartAsync(_time, reuse: _host);
        await restarted.Rpc().EnsureStartedAsync();
        var kept = Assert.Single(restarted.Rpc().Inboxes);
        Assert.Null(kept.Owner);

        _time.Advance(Session); // the kept inbox is due to expire...
        var again = await restarted.AttachAsync("web-1"); // ...but its instance attaches first and adopts it
        Assert.Same(again, kept.Owner);

        Assert.False(await restarted.Rpc().ExpireOrphanAsync(kept)); // the expiry pass that saw it unowned must not delete it
        Assert.False(kept.Deleted);
        Assert.Single(await restarted.InboxRowsAsync());
    }

    /// <summary>A probe that, once told a point, holds the first call that reaches it until <see cref="Open"/>.</summary>
    private sealed class GateProbe : IRequestReplyProbe
    {
        private readonly TaskCompletionSource _open = new(TaskCreationOptions.RunContinuationsAsynchronously);
        private readonly TaskCompletionSource _reached = new(TaskCreationOptions.RunContinuationsAsynchronously);
        private string? _holdAt;

        public Task Reached => _reached.Task;

        public void HoldAt(string point) => _holdAt = point;

        public void Open() => _open.TrySetResult();

        public async Task ReachedAsync(string point, CancellationToken cancellationToken = default)
        {
            if (point != _holdAt || _reached.Task.IsCompleted)
                return;
            _reached.TrySetResult();
            await _open.Task.WaitAsync(cancellationToken);
        }
    }
}
