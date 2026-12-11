using Crossdock.Wire.Events;
using Crossdock.Wire.Requests;
using Crossdock.Messaging.Data.Entities;
using Crossdock.Messaging.Groups;
using Crossdock.Messaging.RequestReply;
using Crossdock.Messaging.Tests.Groups;
using Crossdock.Messaging.Tests.Scheduling;
using Microsoft.Extensions.Time.Testing;
using static Crossdock.Messaging.Tests.RequestReply.RequestReplyTestKit;

namespace Crossdock.Messaging.Tests.RequestReply;

/// <summary>
/// MSG 8 cancellation: the caller's wait ends at once with a typed Cancelled; a request not yet delivered is never delivered
/// (its group skips it, and the skip is recorded); a delivered one is flagged for its responder; a later reply is recorded as
/// late, CANCELLED. The cancel log keeps cancels across a restart until their deadline.
/// </summary>
public sealed class CancelTests : IAsyncLifetime
{
    private readonly FakeTimeProvider _time = new(Start);
    private MessagingTestHost _host = null!;

    public async Task InitializeAsync() => _host = await StartAsync(_time);

    public async Task DisposeAsync() => await _host.DisposeAsync();

    private GroupRuntime Runtime => _host.Get<GroupCoordinator>().Running.Single();

    [Fact]
    public async Task A_request_cancelled_before_delivery_is_never_delivered_and_its_skip_and_cancel_are_recorded()
    {
        await _host.CreateTopicAsync("price-requests", 1);
        await _host.CreateGroupAsync("pricing", topics: ["price-requests"]);
        var web = await _host.AttachAsync("web-1");
        var target = new RequestTarget.Topic("price-requests", "SKU-0001"u8.ToArray());
        var cancelled = await web.AskAsync(target, "SKU-0001", TimeSpan.FromMinutes(2));
        var kept = await web.AskAsync(target, "SKU-0001", TimeSpan.FromMinutes(2), quantity: 2); // same key, behind it

        _time.Advance(TimeSpan.FromSeconds(5));
        Assert.True((await cancelled.CancelAsync()).Ok());
        var error = (await cancelled.Reply.WaitAsync(TimeSpan.FromSeconds(10))).Err();
        Assert.Equal((RequestErrorCode.Cancelled, cancelled.CorrelationId), (error.Code, error.CorrelationId));
        Assert.False((await cancelled.CancelAsync()).Ok()); // already ended: nothing more to cancel
        Assert.True(_host.Rpc().IsCancelled(cancelled.CorrelationId));

        var responder = await _host.JoinAsync("pricing");
        var delivered = responder.PollOk();
        var quantities = await Task.WhenAll(delivered.Select(async d => (await _host.OpenAsync(responder, d)).Request.Quantity));
        Assert.Equal(2, Assert.Single(quantities)); // the key's next request is not held up
        await _host.AnswerAsync(responder, delivered);
        Assert.Equal(2.50m, (await kept.Reply).Ok().UnitPrice);
        Assert.Equal(1, Runtime.SkippedCancelled);

        var skip = Assert.Single(await _host.SkipsAsync());
        Assert.Equal(
            (cancelled.CorrelationId, Runtime.Id, 0L, RequestReplyAudit.Actor, Start.AddSeconds(5).UtcDateTime),
            (skip.CorrelationId, skip.GroupId, skip.Offset, skip.Actor, skip.At));
        var end = Assert.Single(await _host.RequestEndsAsync());
        Assert.Equal(
            (cancelled.CorrelationId, RequestCodes.Cancelled, Caller, Start.AddSeconds(5).UtcDateTime, 120_000L, web.Inbox!.Id),
            (end.CorrelationId, end.EndCode, end.Actor, end.At, end.TimeoutMs, end.InboxId));

        var log = _host.Rpc().Cancellations.Log!;
        Assert.Equal(cancelled.CorrelationId, CancelLogFormat.Decode(log.Records().Single()).CorrelationId); // on disk
    }

    [Fact]
    public async Task A_request_on_a_queue_cancelled_before_delivery_is_skipped_by_its_pointer()
    {
        await _host.DeclareQueueAsync("price-requests");
        await _host.CreateGroupAsync("pricing", queues: ["price-requests"]);
        var web = await _host.AttachAsync("web-1");
        var cancelled = await web.AskAsync(new RequestTarget.Queue("price-requests"), "SKU-0001", TimeSpan.FromMinutes(2));
        Assert.True((await cancelled.CancelAsync()).Ok());

        var responder = await _host.JoinAsync("pricing");
        Assert.Empty(responder.PollOk());
        Assert.Equal(cancelled.CorrelationId, Assert.Single(await _host.SkipsAsync()).CorrelationId);
    }

    [Fact]
    public async Task A_delivered_request_that_is_cancelled_is_flagged_for_its_responder_and_its_reply_is_recorded_late_CANCELLED()
    {
        await _host.CreateTopicAsync("price-requests", 1);
        await _host.CreateGroupAsync("pricing", topics: ["price-requests"]);
        var responder = await _host.JoinAsync("pricing");
        var web = await _host.AttachAsync("web-1");
        var pending = await web.AskAsync(new RequestTarget.Topic("price-requests"), "SKU-0001", TimeSpan.FromMinutes(2));
        using var incoming = await _host.OpenAsync(responder, Assert.Single(responder.PollOk()));
        Assert.False(incoming.IsCancelled);
        Assert.False(incoming.Cancelled.IsCancellationRequested);

        _time.Advance(TimeSpan.FromSeconds(10));
        Assert.True((await pending.CancelAsync()).Ok());
        Assert.True(incoming.IsCancelled); // the responder can check...
        Assert.True(incoming.Cancelled.IsCancellationRequested); // ...or be stopped by its token

        Assert.Equal(ReplySent.Sent, (await incoming.ReplyAsync(QuoteFor(incoming.Request, "too-late"))).Ok());
        Assert.Equal(RequestErrorCode.Cancelled, (await pending.Reply).Err().Code);
        var late = Assert.Single(await _host.LateRepliesAsync());
        Assert.Equal((pending.CorrelationId, RequestCodes.Cancelled, Responder), (late.Row.CorrelationId, late.Row.ReasonCode, late.RepliedBy));

        // a delivery opened after the cancel is cancelled from the start
        using var again = await _host.OpenAsync(responder, incoming.Delivery);
        Assert.True(again.Cancelled.IsCancellationRequested);
    }

    [Fact]
    public async Task The_cancel_log_survives_a_restart_and_a_cancel_ends_at_the_request_deadline_with_a_tombstone()
    {
        await _host.CreateTopicAsync("price-requests", 1);
        await _host.CreateGroupAsync("pricing", topics: ["price-requests"]);
        var web = await _host.AttachAsync("web-1");
        var pending = await web.AskAsync(new RequestTarget.Topic("price-requests"), "SKU-0001", TimeSpan.FromMinutes(2));
        Assert.True((await pending.CancelAsync()).Ok());
        await _host.StopAsync();

        await using var restarted = await StartAsync(_time, reuse: _host);
        await restarted.Rpc().EnsureStartedAsync();
        Assert.True(restarted.Rpc().IsCancelled(pending.CorrelationId)); // rebuilt from the cancel log
        var responder = await restarted.JoinAsync("pricing");
        Assert.Empty(responder.PollOk()); // still never delivered
        Assert.Single(await restarted.SkipsAsync());
        Assert.Single(await restarted.RequestEndsAsync()); // the CANCELLED row is not written twice

        _time.Advance(TimeSpan.FromMinutes(2)); // the request's deadline
        Assert.False(restarted.Rpc().IsCancelled(pending.CorrelationId));
        Assert.Equal(0, restarted.Rpc().Cancellations.Count);
        for (var i = 0; i < 500 && restarted.Rpc().Cancellations.Tombstones == 0; i++)
            await Task.Delay(TimeSpan.FromMilliseconds(10), TimeProvider.System);
        Assert.Equal(1, restarted.Rpc().Cancellations.Tombstones);
        Assert.True(restarted.Rpc().Cancellations.Log!.Records().Last().IsTombstone);
    }

    [Fact]
    public async Task Two_open_deliveries_of_one_request_both_see_its_cancel_after_one_of_them_is_disposed()
    {
        await _host.CreateTopicAsync("price-requests", 1);
        await _host.CreateGroupAsync("pricing", topics: ["price-requests"]);
        var responder = await _host.JoinAsync("pricing");
        var web = await _host.AttachAsync("web-1");
        var pending = await web.AskAsync(new RequestTarget.Topic("price-requests"), "SKU-0001", TimeSpan.FromMinutes(2));
        var delivery = Assert.Single(responder.PollOk());
        var first = await _host.OpenAsync(responder, delivery);
        using var second = await _host.OpenAsync(responder, delivery); // for example a redelivery still being handled
        Assert.Equal(1, _host.Rpc().Cancellations.Watched);

        first.Dispose(); // the first responder is done; the second still watches
        Assert.Equal(1, _host.Rpc().Cancellations.Watched);
        Assert.True((await pending.CancelAsync()).Ok());
        Assert.True(second.Cancelled.IsCancellationRequested);

        second.Dispose();
        Assert.Equal(0, _host.Rpc().Cancellations.Watched);
    }
}
