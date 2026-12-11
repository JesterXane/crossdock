using Crossdock.Wire.Events;
using Crossdock.Wire.Requests;
using Crossdock.Messaging.Broker;
using Crossdock.Messaging.Data.Entities;
using Crossdock.Messaging.Groups.Offsets;
using Crossdock.Messaging.RequestReply;
using Crossdock.Messaging.Storage;
using Crossdock.Messaging.Tests.Groups;
using Crossdock.Messaging.Tests.Scheduling;
using Microsoft.EntityFrameworkCore;
using Microsoft.EntityFrameworkCore.Diagnostics;
using Microsoft.Extensions.Time.Testing;
using static Crossdock.Messaging.Tests.RequestReply.RequestReplyTestKit;

namespace Crossdock.Messaging.Tests.RequestReply;

/// <summary>
/// MSG 8 reply inboxes: one per requester instance, created with its first request, kept alive by heartbeats and by waiting
/// callers, deleted after the session timeout (its unread replies recorded as late), kept one more session timeout after a
/// restart for its instance to attach again.
/// </summary>
public sealed class InboxTests : IAsyncLifetime
{
    private static readonly TimeSpan Session = RequestReplyOptions.DefaultInboxSessionTimeout;

    private readonly FakeTimeProvider _time = new(Start);
    private MessagingTestHost _host = null!;

    public async Task InitializeAsync()
    {
        _host = await StartAsync(_time);
        await _host.CreateTopicAsync("price-requests", 1);
        await _host.CreateGroupAsync("pricing", topics: ["price-requests"]);
    }

    public async Task DisposeAsync() => await _host.DisposeAsync();

    private static RequestTarget Target => new RequestTarget.Topic("price-requests");

    [Fact]
    public async Task An_inbox_is_created_with_the_first_request_as_a_hidden_one_partition_topic_and_a_row()
    {
        var web = await _host.AttachAsync("web-1");
        Assert.Null(web.Inbox);
        Assert.Empty(await _host.InboxRowsAsync());

        await web.AskAsync(Target, "SKU-0001", TimeSpan.FromSeconds(30));
        await web.AskAsync(Target, "SKU-0002", TimeSpan.FromSeconds(30));

        var row = Assert.Single(await _host.InboxRowsAsync()); // one inbox for every request of the instance
        var topic = await _host.TopicAsync(InboxNames.Topic(row.Id));
        Assert.Equal((web.Inbox!.Id, "web-1", topic.Id, Start.UtcDateTime), (row.Id, row.InstanceId, row.TopicId, row.CreatedAt));
        Assert.Equal("__rpc.inbox." + row.Id.ToString("D"), topic.Name);
        Assert.Single(topic.Layout.Partitions);
        var config = topic.Definition.Config;
        Assert.Equal((CleanupPolicy.Delete, FsyncPolicy.BeforeAcknowledgement), (config.CleanupPolicy, config.FsyncPolicy));
        Assert.Equal((long)(RequestReplyOptions.DefaultMaxTimeout + RequestReplyOptions.DefaultMaxTimeout).TotalMilliseconds, config.RetentionMs);
    }

    [Fact]
    public async Task A_second_attach_of_a_live_instance_is_refused_with_InboxInUse()
    {
        await _host.AttachAsync("web-1");
        var second = await _host.Rpc().AttachAsync("web-1");
        Assert.Equal(RequestErrorCode.InboxInUse, second.Err().Code);
        await Assert.ThrowsAsync<ArgumentException>(() => _host.Rpc().AttachAsync("__rpc"));
        await Assert.ThrowsAsync<ArgumentException>(() => _host.Rpc().AttachAsync("web 1"));
    }

    [Fact]
    public async Task Heartbeats_keep_an_instance_alive_and_without_them_it_expires_and_its_inbox_is_deleted()
    {
        var web = await _host.AttachAsync("web-1");
        var answered = await web.AskAsync(Target, "SKU-0001", TimeSpan.FromSeconds(1));
        _time.Advance(TimeSpan.FromSeconds(1));
        Assert.Equal(RequestErrorCode.TimedOut, (await answered.Reply).Err().Code);
        var inbox = web.Inbox!;

        _time.Advance(Session - TimeSpan.FromSeconds(2)); // 1 s before the session timeout (from the send)
        Assert.True(web.Heartbeat().Ok());
        _time.Advance(Session - TimeSpan.FromMilliseconds(1));
        await _host.Rpc().TickAsync();
        Assert.False(web.IsExpired); // the heartbeat moved it on

        _time.Advance(TimeSpan.FromMilliseconds(1));
        await _host.Rpc().TickAsync();
        Assert.True(web.IsExpired);
        Assert.True(inbox.Deleted);
        Assert.Empty(await _host.InboxRowsAsync());
        Assert.Null(await _host.Get<MessageBroker>().GetTopicAsync(InboxNames.Topic(inbox.Id)));
        Assert.Equal(1, _host.Rpc().ExpiredInboxes);
        Assert.Equal(RequestErrorCode.InboxExpired, web.Heartbeat().Err().Code);
        Assert.Equal(RequestErrorCode.InboxExpired, (await web.SendAsync<PriceQuery, PriceQuote>(Target, new PriceQuery("SKU", 1), TimeSpan.FromSeconds(1), Caller)).Err().Code);

        var again = await _host.AttachAsync("web-1"); // the id is free again
        await again.AskAsync(Target, "SKU-0002", TimeSpan.FromSeconds(30));
        Assert.NotEqual(inbox.Id, again.Inbox!.Id); // with a new inbox
    }

    [Fact]
    public async Task A_caller_still_waiting_keeps_its_instance_alive()
    {
        var web = await _host.AttachAsync("web-1");
        var pending = await web.AskAsync(Target, "SKU-0001", TimeSpan.FromMinutes(2));
        _time.Advance(TimeSpan.FromMinutes(1));
        await _host.Rpc().TickAsync();
        _time.Advance(TimeSpan.FromSeconds(59));
        await _host.Rpc().TickAsync();
        Assert.False(web.IsExpired);

        _time.Advance(TimeSpan.FromSeconds(1)); // the wait ends at its deadline...
        Assert.Equal(RequestErrorCode.TimedOut, (await pending.Reply).Err().Code);
        _time.Advance(Session); // ...and the session timeout runs from the last tick that saw it waiting
        await _host.Rpc().TickAsync();
        Assert.True(web.IsExpired);
    }

    [Fact]
    public async Task A_reply_to_an_inbox_that_was_deleted_is_recorded_late_INBOX_EXPIRED()
    {
        var responder = await _host.JoinAsync("pricing");
        var web = await _host.AttachAsync("web-1");
        await web.AskAsync(Target, "SKU-0001", TimeSpan.FromMinutes(5));
        using var incoming = await _host.OpenAsync(responder, Assert.Single(responder.PollOk()));
        await web.DetachAsync();

        Assert.Equal(ReplySent.InboxGone, (await incoming.ReplyAsync(QuoteFor(incoming.Request, "x"))).Ok());
        var late = Assert.Single(await _host.LateRepliesAsync());
        Assert.Equal((RequestCodes.InboxExpired, Responder, (LateReplyPosition?)null), (late.Row.ReasonCode, late.RepliedBy, late.Position));
    }

    [Fact]
    public async Task Detaching_ends_waiting_callers_with_Stopped_and_deletes_the_inbox()
    {
        var web = await _host.AttachAsync("web-1");
        var pending = await web.AskAsync(Target, "SKU-0001", TimeSpan.FromMinutes(5));
        await web.DetachAsync();
        Assert.Equal(RequestErrorCode.Stopped, (await pending.Reply).Err().Code);
        Assert.Empty(await _host.InboxRowsAsync());
        Assert.Empty(_host.Rpc().Inboxes);
    }

    [Fact]
    public async Task After_a_restart_an_inbox_waits_one_session_timeout_for_its_instance_and_one_that_attaches_adopts_it()
    {
        var web = await _host.AttachAsync("web-1");
        var before = await web.AskAsync(Target, "SKU-0001", TimeSpan.FromMinutes(5));
        var inboxId = web.Inbox!.Id;
        await _host.StopAsync(); // the requester's process stops; the request is still in the topic

        await using var restarted = await StartAsync(_time, reuse: _host);
        await restarted.Rpc().EnsureStartedAsync();
        var kept = Assert.Single(restarted.Rpc().Inboxes);
        Assert.Equal((inboxId, "web-1", (RequesterInstance?)null), (kept.Id, kept.InstanceId, kept.Owner));

        var responder = await restarted.JoinAsync("pricing");
        await restarted.AnswerAsync(responder, responder.PollOk()); // appended, unread: nobody owns the inbox yet
        Assert.Empty(await restarted.LateRepliesAsync());

        _time.Advance(Session - TimeSpan.FromMilliseconds(1));
        await restarted.Rpc().TickAsync();
        Assert.False(kept.Deleted);

        var again = await restarted.AttachAsync("web-1"); // adopts it, and reads what it holds: no caller waits for it any more
        Assert.Same(kept, again.Inbox);
        var late = Assert.Single(await restarted.LateRepliesAsync());
        Assert.Equal((before.CorrelationId, RequestCodes.Unmatched, 0L), (late.Row.CorrelationId, late.Row.ReasonCode, late.Position!.InboxOffset));

        var next = await again.AskAsync(Target, "SKU-0002", TimeSpan.FromMinutes(5));
        await restarted.AnswerAsync(responder, responder.PollOk());
        Assert.Equal("SKU-0002", (await next.Reply).Ok().Sku); // the adopted inbox works as before
        Assert.Equal(inboxId, again.Inbox!.Id);
    }

    [Fact]
    public async Task After_a_restart_an_inbox_nobody_attaches_to_expires_and_its_unread_replies_are_recorded_INBOX_EXPIRED()
    {
        var web = await _host.AttachAsync("web-1");
        var before = await web.AskAsync(Target, "SKU-0001", TimeSpan.FromMinutes(5));
        var inboxId = web.Inbox!.Id;
        await _host.StopAsync();

        await using var restarted = await StartAsync(_time, reuse: _host);
        var responder = await restarted.JoinAsync("pricing");
        await restarted.AnswerAsync(responder, responder.PollOk());
        _time.Advance(Session);
        await restarted.Rpc().TickAsync();

        Assert.Empty(restarted.Rpc().Inboxes);
        Assert.Empty(await restarted.InboxRowsAsync());
        Assert.Null(await restarted.Get<MessageBroker>().GetTopicAsync(InboxNames.Topic(inboxId)));
        var late = Assert.Single(await restarted.LateRepliesAsync());
        Assert.Equal(
            (before.CorrelationId, RequestCodes.InboxExpired, inboxId, Responder, 0L),
            (late.Row.CorrelationId, late.Row.ReasonCode, late.Row.InboxId, late.RepliedBy, late.Position!.InboxOffset));
    }

    [Theory]
    [InlineData(true)]
    [InlineData(false)]
    public async Task A_reply_delivered_before_a_restart_is_not_read_again_after_it(bool attachAgain)
    {
        var web = await _host.AttachAsync("web-1");
        var answered = await web.AskAsync(Target, "SKU-0001", TimeSpan.FromMinutes(5));
        var responder = await _host.JoinAsync("pricing");
        await _host.AnswerAsync(responder, responder.PollOk());
        Assert.Equal("SKU-0001", (await answered.Reply).Ok().Sku);
        var inboxId = web.Inbox!.Id;
        var partition = Assert.Single((await _host.TopicAsync(InboxNames.Topic(inboxId))).Layout.Partitions).Id;
        var key = new OffsetKey(inboxId, partition, OffsetRecord.InboxReadType);
        Assert.Equal(1L, _host.Get<OffsetsStore>().Get(key)!.Committed); // committed before the reply's append returned
        await _host.StopAsync();

        await using var restarted = await StartAsync(_time, reuse: _host);
        if (attachAgain)
        {
            var again = await restarted.AttachAsync("web-1"); // adopts the inbox and reads on from offset 1
            Assert.Equal(inboxId, again.Inbox!.Id);
        }
        else
        {
            _time.Advance(Session);
            await restarted.Rpc().TickAsync(); // nobody attached: the inbox expires, and its read reply is not INBOX_EXPIRED
            Assert.Empty(restarted.Rpc().Inboxes);
            Assert.Null(restarted.Get<OffsetsStore>().Get(key)); // tombstoned with the inbox
        }

        Assert.Empty(await restarted.LateRepliesAsync());
    }

    [Fact]
    public async Task Group_code_ignores_an_inbox_read_position_even_one_whose_inbox_id_is_a_groups_id()
    {
        await _host.CreateTopicAsync("other", 1);
        var group = await _host.CreateGroupAsync("other-group", topics: ["other"]);
        var store = _host.Get<OffsetsStore>();
        var key = new OffsetKey(group.Id, Guid.Parse("01938c2e-0000-7000-8000-0000000000ff"), OffsetRecord.InboxReadType);
        await store.WriteAsync(key, new OffsetSnapshot(4, 0, []), 4);

        Assert.DoesNotContain(key, store.KeysOf(group.Id));
        Assert.DoesNotContain(group.Id, store.GroupsWithPendingDeadLetters());
        Assert.True((await _host.GroupAsync(c => c.HandleAsync(new Crossdock.Messaging.Groups.DeleteGroup("other-group")))).IsSuccess);
        Assert.Equal(4L, store.Get(key)!.Committed); // deleting the group did not tombstone it
        Assert.Contains((group.Id, key.PartitionId, 4L), store.InboxReadPositions());
    }

    [Fact]
    public async Task A_failed_inbox_creation_refuses_the_send_with_InboxUnavailable_and_the_next_send_creates_it()
    {
        var failing = new FailInboxRows { Fail = true };
        await using var host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions
        {
            Time = _time, Jitter = FixedJitter.Full, BackgroundServices = false, ExtraInterceptors = [failing],
        });
        await host.CreateTopicAsync("price-requests", 1);
        var web = await host.AttachAsync("web-1");

        var refused = await web.SendAsync<PriceQuery, PriceQuote>(Target, new PriceQuery("SKU-0001", 1), TimeSpan.FromSeconds(30), Caller);

        Assert.Equal(RequestErrorCode.InboxUnavailable, refused.Err().Code); // a typed result: the send does not throw
        Assert.Null(web.Inbox);
        Assert.Empty(await host.InboxRowsAsync());
        Assert.Equal(0, web.Waiting);
        Assert.All((await host.TopicAsync("price-requests")).Handles, h => Assert.Equal(0L, h.Log!.LogEndOffset)); // nothing was sent

        failing.Fail = false;
        await web.AskAsync(Target, "SKU-0002", TimeSpan.FromSeconds(30));
        Assert.Single(await host.InboxRowsAsync());
        Assert.NotNull(web.Inbox);
    }

    /// <summary>Makes saving a new reply-inbox row fail, as a full disk or a lost database would.</summary>
    private sealed class FailInboxRows : SaveChangesInterceptor
    {
        public volatile bool Fail;

        public override ValueTask<InterceptionResult<int>> SavingChangesAsync(DbContextEventData eventData, InterceptionResult<int> result, CancellationToken cancellationToken = default)
        {
            if (Fail && eventData.Context!.ChangeTracker.Entries<ReplyInboxRow>().Any(e => e.State == EntityState.Added))
                throw new DbUpdateException("Simulated failure saving a reply inbox.");
            return base.SavingChangesAsync(eventData, result, cancellationToken);
        }
    }
}
