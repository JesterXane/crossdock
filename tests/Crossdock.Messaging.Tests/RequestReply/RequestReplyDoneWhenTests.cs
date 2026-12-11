using Crossdock.Wire.Events;
using Crossdock.Wire.Requests;
using Crossdock.Eventing.Wire;
using Crossdock.Messaging.Data.Entities;
using Crossdock.Messaging.RequestReply;
using Crossdock.Messaging.Tests.Groups;
using Microsoft.Extensions.Time.Testing;
using static Crossdock.Messaging.Tests.RequestReply.RequestReplyTestKit;

namespace Crossdock.Messaging.Tests.RequestReply;

/// <summary>
/// The MSG 8 "Done when", exactly: 1,000 concurrent requests from several requester instances each get their own reply;
/// a request with no responder fails with a typed timeout at exactly the set time; a reply after the timeout does not reach
/// the caller and is recorded with its responder and reason.
/// </summary>
public sealed class RequestReplyDoneWhenTests : IAsyncLifetime
{
    private readonly FakeTimeProvider _time = new(Start);
    private MessagingTestHost _host = null!;

    public async Task InitializeAsync() => _host = await StartAsync(_time);

    public async Task DisposeAsync() => await _host.DisposeAsync();

    [Fact]
    public async Task Done_when_1000_concurrent_requests_from_three_instances_each_get_their_own_reply_matched_by_correlation_id()
    {
        await _host.DeclareQueueAsync("price-requests", partitions: 4);
        await _host.CreateGroupAsync("pricing", queues: ["price-requests"]);
        GroupMemberSet members = new([await _host.JoinAsync("pricing"), await _host.JoinAsync("pricing"), await _host.JoinAsync("pricing")]);
        RequesterInstance[] instances = [await _host.AttachAsync("web-1"), await _host.AttachAsync("web-2"), await _host.AttachAsync("web-3")];
        var target = new RequestTarget.Queue("price-requests");

        // 1,000 callers at once, spread over the three instances; each asks for its own SKU and quantity.
        var sends = Enumerable.Range(0, 1_000).Select(i => instances[i % 3].AskAsync(target, $"SKU-{i:D4}", TimeSpan.FromMinutes(2), quantity: i + 1));
        var pending = await Task.WhenAll(sends);
        Assert.Equal(1_000, pending.Select(p => p.CorrelationId).Distinct().Count());
        Assert.All(instances, i => Assert.Equal(i == instances[0] ? 334 : 333, i.Waiting));

        // Three responders answer what MSG 4 gives them. The requests have no key, so the sticky partitioner (MSG 2) places
        // them and the split between responders varies; only the answers are checked, not the split.
        var answered = await members.ServeAllAsync(_host);
        Assert.Equal(1_000, answered.Values.Sum());
        Assert.Equal(1_000, members.Seen.Count); // each request was answered once, under its own correlation id

        // Every caller gets the reply to its own request.
        for (var i = 0; i < pending.Length; i++)
        {
            var reply = (await pending[i].Reply.WaitAsync(TimeSpan.FromSeconds(30))).Ok();
            Assert.Equal($"SKU-{i:D4}", members.Seen[pending[i].CorrelationId]); // the request under this caller's id was its own
            Assert.Equal($"SKU-{i:D4}", reply.Sku);
            Assert.Equal((i + 1) * 1.25m, reply.UnitPrice);
        }

        Assert.All(instances, i => Assert.Equal(0, i.Waiting));
        Assert.Equal(1_000, instances.Sum(i => i.Counts.Replied));
        Assert.Equal(0, instances.Sum(i => i.Counts.Late + i.Counts.Duplicates + i.Counts.Unmatched));
        Assert.Empty(await _host.LateRepliesAsync());
        Assert.Empty(await _host.RequestEndsAsync()); // a successful round trip is counted, not stored
    }

    [Fact]
    public async Task Done_when_a_request_with_no_responder_fails_with_a_typed_timeout_at_exactly_the_set_time()
    {
        await _host.CreateTopicAsync("price-requests", 1);
        var web = await _host.AttachAsync("web-1");
        var request = await web.AskAsync(new RequestTarget.Topic("price-requests"), "SKU-0001", TimeSpan.FromMinutes(2));
        Assert.Equal(AtTick(2), request.Deadline);

        _time.Advance(TimeSpan.FromMinutes(2) - TimeSpan.FromMilliseconds(1));
        Assert.False(request.Reply.IsCompleted); // 1 ms before the deadline: still waiting
        Assert.Equal(1, web.Waiting);
        Assert.Empty(await _host.RequestEndsAsync());

        _time.Advance(TimeSpan.FromMilliseconds(1));
        var error = (await request.Reply.WaitAsync(TimeSpan.FromSeconds(10))).Err();
        Assert.Equal((RequestErrorCode.TimedOut, request.CorrelationId), (error.Code, error.CorrelationId)); // a value, not an exception
        Assert.Equal("No reply within 00:02:00.", error.Message);

        var end = Assert.Single(await _host.RequestEndsAsync());
        Assert.Equal(
            (request.CorrelationId, RequestCodes.TimedOut, RequestReplyBroker.Actor, AtTick(2).UtcDateTime, RequestCodes.Topic, 120_000L),
            (end.CorrelationId, end.EndCode, end.Actor, end.At, end.TargetKindCode, end.TimeoutMs));
        Assert.Equal(web.Inbox!.Id, end.InboxId);
    }

    [Fact]
    public async Task Done_when_a_reply_after_the_timeout_does_not_reach_the_caller_and_is_recorded_with_its_responder_and_reason()
    {
        await _host.CreateTopicAsync("price-requests", 1);
        await _host.CreateGroupAsync("pricing", topics: ["price-requests"]);
        var responder = await _host.JoinAsync("pricing");
        var web = await _host.AttachAsync("web-1");
        var request = await web.AskAsync(new RequestTarget.Topic("price-requests"), "SKU-0001", TimeSpan.FromMinutes(2));
        var delivery = Assert.Single(responder.PollOk()); // the responder starts work in time...

        _time.Advance(TimeSpan.FromMinutes(3)); // ...but is slow: the caller times out at tick 2
        Assert.Equal(RequestErrorCode.TimedOut, (await request.Reply.WaitAsync(TimeSpan.FromSeconds(10))).Err().Code);

        using (var incoming = await _host.OpenAsync(responder, delivery))
            Assert.Equal(ReplySent.Sent, (await incoming.ReplyAsync(QuoteFor(incoming.Request, "slow"))).Ok());

        // The caller's result stays TimedOut, and the table never counted the reply as delivered: it was matched as late.
        Assert.Equal(RequestErrorCode.TimedOut, (await request.Reply).Err().Code);
        Assert.Equal(new ReplyCounts(Registered: 1, Replied: 0, TimedOut: 1, Cancelled: 0, Late: 1, Duplicates: 0, Unmatched: 0), web.Counts);
        var late = Assert.Single(await _host.LateRepliesAsync());
        Assert.Equal(
            (request.CorrelationId, RequestCodes.TimedOut, RequestReplyAudit.Actor, AtTick(3).UtcDateTime, web.Inbox!.Id, Responder),
            (late.Row.CorrelationId, late.Row.ReasonCode, late.Row.Actor, late.Row.At, late.Row.InboxId, late.RepliedBy));
        Assert.Equal(0, late.Position!.InboxOffset); // where it lies in the inbox
    }
}

/// <summary>Several members of one responder group, served round by round until no request is left.</summary>
internal sealed class GroupMemberSet(IReadOnlyList<Crossdock.Messaging.Groups.GroupMember> members)
{
    /// <summary>Every request answered, by its correlation id: the SKU it asked about.</summary>
    public Dictionary<Guid, string> Seen { get; } = [];

    public async Task<Dictionary<int, int>> ServeAllAsync(MessagingTestHost host, int rounds = 10_000)
    {
        var answered = Enumerable.Range(0, members.Count).ToDictionary(i => i, _ => 0);
        for (var round = 0; round < rounds; round++)
        {
            var any = false;
            for (var m = 0; m < members.Count; m++)
            {
                var batch = members[m].PollOk(max: 50);
                if (batch.Count == 0)
                    continue;
                any = true;
                foreach (var delivery in batch)
                {
                    var correlationId = RpcHeaders.CorrelationOf(delivery.Message.Headers) ?? throw new InvalidOperationException("A request without a correlation id.");
                    Seen.Add(correlationId, WireMessages.Decode<PriceQuery>(delivery.Message.Value).Value.Sku);
                }

                answered[m] += await host.AnswerAsync(members[m], batch, $"member-{m}");
            }

            if (!any)
                break;
        }

        return answered;
    }
}
