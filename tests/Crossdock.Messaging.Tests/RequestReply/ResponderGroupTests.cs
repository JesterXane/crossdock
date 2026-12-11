using Crossdock.Wire.Events;
using Crossdock.Wire.Requests;
using Crossdock.Messaging.Data.Entities;
using Crossdock.Messaging.Groups;
using Crossdock.Messaging.Groups.DeadLetters;
using Crossdock.Messaging.Groups.Retries;
using Crossdock.Messaging.Groups.Shadows;
using Crossdock.Messaging.RequestReply;
using Crossdock.Messaging.Tests.Groups;
using Microsoft.Extensions.Time.Testing;
using static Crossdock.Messaging.Tests.RequestReply.RequestReplyTestKit;

namespace Crossdock.Messaging.Tests.RequestReply;

/// <summary>
/// MSG 8 responders are ordinary MSG 4 consumer groups: the work is shared by the members; a retried request (MSG 5) that
/// is answered twice reaches its caller once (the second reply is recorded as a duplicate); a request given up on gets a
/// DeadLettered error reply; a redriven request's reply is recorded, not delivered; a shadow's replies (MSG 6) go to its
/// result sink only.
/// </summary>
public sealed class ResponderGroupTests : IAsyncLifetime
{
    private readonly FakeTimeProvider _time = new(Start);
    private MessagingTestHost _host = null!;

    public async Task InitializeAsync() => _host = await StartAsync(_time);

    public async Task DisposeAsync() => await _host.DisposeAsync();

    private GroupRuntime Runtime(string group) => _host.Get<GroupCoordinator>().Running.Single(r => r.Name == group);

    [Fact]
    public async Task The_members_of_a_responder_group_share_the_requests()
    {
        await _host.CreateTopicAsync("price-requests", 3);
        await _host.CreateGroupAsync("pricing", topics: ["price-requests"]);
        GroupMemberSet members = new([await _host.JoinAsync("pricing"), await _host.JoinAsync("pricing"), await _host.JoinAsync("pricing")]);
        var web = await _host.AttachAsync("web-1");
        var pending = await Task.WhenAll(Enumerable.Range(0, 60).Select(i =>
            web.AskAsync(new RequestTarget.Topic("price-requests", System.Text.Encoding.UTF8.GetBytes($"SKU-{i:D4}")), $"SKU-{i:D4}", TimeSpan.FromMinutes(1))));

        var answered = await members.ServeAllAsync(_host);
        Assert.Equal(3, answered.Values.Count(n => n > 0));
        Assert.Equal(60, answered.Values.Sum());
        var quotedBy = (await Task.WhenAll(pending.Select(async p => (await p.Reply).Ok().QuotedBy))).Distinct().Order();
        Assert.Equal(["member-0", "member-1", "member-2"], quotedBy);
    }

    [Fact]
    public async Task A_retried_request_answered_twice_reaches_its_caller_once_and_the_duplicate_is_recorded()
    {
        await _host.CreateTopicAsync("price-requests", 1);
        await _host.CreateGroupAsync("pricing", topics: ["price-requests"]);
        var responder = await _host.JoinAsync("pricing");
        var web = await _host.AttachAsync("web-1");
        var pending = await web.AskAsync(new RequestTarget.Topic("price-requests"), "SKU-0001", TimeSpan.FromMinutes(1));

        // The responder replies, then fails before its ack (here: a nack), so the group delivers the request again.
        var first = Assert.Single(responder.PollOk());
        using (var incoming = await _host.OpenAsync(responder, first))
            await incoming.ReplyAsync(QuoteFor(incoming.Request, "first"));
        Assert.True((await responder.NackAsync(first, reason: "crashed before the ack")).IsSuccess);
        Assert.Equal("first", (await pending.Reply).Ok().QuotedBy);

        _time.Advance(TimeSpan.FromSeconds(1)); // the retry's backoff
        var second = Assert.Single(responder.PollOk());
        Assert.Equal(2, second.Attempt);
        await _host.AnswerAsync(responder, [second], "second");

        Assert.Equal("first", (await pending.Reply).Ok().QuotedBy); // delivered once
        Assert.Equal(1, web.Counts.Duplicates);
        var late = Assert.Single(await _host.LateRepliesAsync());
        Assert.Equal((pending.CorrelationId, RequestCodes.Duplicate, Responder), (late.Row.CorrelationId, late.Row.ReasonCode, late.RepliedBy));
    }

    [Fact]
    public async Task A_request_given_up_on_gets_a_DeadLettered_error_reply_and_a_redriven_one_is_recorded_not_delivered()
    {
        await _host.CreateTopicAsync("price-requests", 1);
        await _host.CreateGroupAsync("pricing", topics: ["price-requests"]);
        Assert.True((await _host.GroupAsync(c => c.HandleAsync(new SetRetryPolicy("pricing", new SubscriptionTarget.Topic("price-requests"), RetryPolicy.Default with { MaxAttempts = 1 })))).IsSuccess);
        var responder = await _host.JoinAsync("pricing");
        var web = await _host.AttachAsync("web-1");
        var pending = await web.AskAsync(new RequestTarget.Topic("price-requests"), "SKU-0001", TimeSpan.FromMinutes(1));

        Assert.True((await responder.NackAsync(Assert.Single(responder.PollOk()), reason: "price list unavailable")).IsSuccess);
        await Runtime("pricing").PumpDeadLettersAsync();

        var error = (await pending.Reply.WaitAsync(TimeSpan.FromSeconds(10))).Err();
        Assert.Equal((RequestErrorCode.DeadLettered, pending.CorrelationId), (error.Code, error.CorrelationId));
        Assert.Contains("Given up after 1 attempts", error.Message);
        Assert.Contains("price list unavailable", error.Message);
        Assert.Equal(1, _host.Rpc().DeadLetterReplies);
        Assert.Empty(await _host.RequestEndsAsync()); // it did not time out: the caller learned at once

        await _host.RedriveAsync("pricing", "price-requests", DeadLetterFilter.All);
        var redriven = Assert.Single(responder.PollOk());
        await _host.AnswerAsync(responder, [redriven], "redriven");
        var late = Assert.Single(await _host.LateRepliesAsync());
        Assert.Equal((pending.CorrelationId, RequestCodes.Duplicate, Responder), (late.Row.CorrelationId, late.Row.ReasonCode, late.RepliedBy));
    }

    [Fact]
    public async Task A_shadow_groups_reply_goes_to_its_result_sink_only()
    {
        await _host.CreateTopicAsync("price-requests", 1);
        await _host.CreateGroupAsync("pricing", topics: ["price-requests"]);
        await _host.ShadowOkAsync(c => c.HandleAsync(new CreateShadow("pricing", "pricing-v2", null)));
        var live = await _host.JoinAsync("pricing");
        var shadow = await _host.JoinAsync("pricing-v2");
        var web = await _host.AttachAsync("web-1");
        var pending = await web.AskAsync(new RequestTarget.Topic("price-requests"), "SKU-0001", TimeSpan.FromMinutes(1));

        var shadowDelivery = Assert.Single(shadow.PollOk());
        using (var incoming = await _host.OpenAsync(shadow, shadowDelivery))
            Assert.Equal(ReplySent.ToResultSink, (await incoming.ReplyAsync(QuoteFor(incoming.Request, "v2"))).Ok());
        await shadow.AckOkAsync([shadowDelivery]);
        Assert.False(pending.Reply.IsCompleted); // the shadow's reply did not reach the caller

        await _host.AnswerAsync(live, live.PollOk(), "v1");
        Assert.Equal("v1", (await pending.Reply).Ok().QuotedBy);
        Assert.Empty(await _host.LateRepliesAsync());
        Assert.Equal(1, _host.Rpc().Replies); // only the live reply was sent to the inbox
    }

    [Fact]
    public async Task A_shadow_group_giving_up_on_a_request_sends_no_error_reply_to_the_caller()
    {
        await _host.CreateTopicAsync("price-requests", 1);
        await _host.CreateGroupAsync("pricing", topics: ["price-requests"]);
        await _host.ShadowOkAsync(c => c.HandleAsync(new CreateShadow("pricing", "pricing-v2", null)));
        Assert.True((await _host.GroupAsync(c => c.HandleAsync(new SetRetryPolicy("pricing-v2", new SubscriptionTarget.Topic("price-requests"), RetryPolicy.Default with { MaxAttempts = 1 })))).IsSuccess);
        var live = await _host.JoinAsync("pricing");
        var shadow = await _host.JoinAsync("pricing-v2");
        var web = await _host.AttachAsync("web-1");
        var pending = await web.AskAsync(new RequestTarget.Topic("price-requests"), "SKU-0001", TimeSpan.FromMinutes(1));

        Assert.True((await shadow.NackAsync(Assert.Single(shadow.PollOk()), reason: "v2 bug")).IsSuccess);
        await Runtime("pricing-v2").PumpDeadLettersAsync();
        Assert.Equal(0, _host.Rpc().DeadLetterReplies);
        Assert.False(pending.Reply.IsCompleted); // the shadow's dead letter did not reach the caller

        await _host.AnswerAsync(live, live.PollOk(), "v1");
        Assert.Equal("v1", (await pending.Reply).Ok().QuotedBy);
        Assert.Empty(await _host.LateRepliesAsync());
    }
}
