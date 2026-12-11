using System.Text;
using Crossdock.Wire.Events;
using Crossdock.Wire.Requests;
using Crossdock.Messaging.Broker;
using Crossdock.Messaging.Data.Entities;
using Crossdock.Messaging.Exchanges;
using Crossdock.Messaging.Groups;
using Crossdock.Messaging.Groups.DeadLetters;
using Crossdock.Messaging.Groups.Priority;
using Crossdock.Messaging.RequestReply;
using Crossdock.Messaging.Scheduling;
using Crossdock.Messaging.Storage;
using Crossdock.Messaging.Tests.Groups;
using Crossdock.Messaging.Tests.Scheduling;
using Microsoft.Extensions.DependencyInjection;
using Microsoft.Extensions.Time.Testing;
using static Crossdock.Messaging.Tests.RequestReply.RequestReplyTestKit;

namespace Crossdock.Messaging.Tests.RequestReply;

/// <summary>
/// MSG 8 on the wire: a request carries its correlation id, reply-to and deadline in reserved <c>__rpc.</c> headers (refused
/// from producers); its TTL is its timeout (an expired request is dead-lettered EXPIRED and never handled); it goes to a
/// topic, a queue or an exchange; and the checks on a send.
/// </summary>
public sealed class RequestWireTests : IAsyncLifetime
{
    private readonly FakeTimeProvider _time = new(Start);
    private MessagingTestHost _host = null!;

    public async Task InitializeAsync() => _host = await StartAsync(_time);

    public async Task DisposeAsync() => await _host.DisposeAsync();

    private static byte[] Header(LogRecord record, string name) => record.Headers.Last(h => h.Key == name).Value!;

    [Fact]
    public async Task A_request_carries_its_version_correlation_id_reply_to_and_deadline_and_its_reply_carries_the_responder()
    {
        await _host.CreateTopicAsync("price-requests", 1);
        await _host.CreateGroupAsync("pricing", topics: ["price-requests"]);
        var responder = await _host.JoinAsync("pricing");
        var web = await _host.AttachAsync("web-1");
        var pending = await web.AskAsync(new RequestTarget.Topic("price-requests", Encoding.UTF8.GetBytes("SKU-0001")), "SKU-0001", TimeSpan.FromSeconds(30));

        var request = (await _host.TopicAsync("price-requests")).Records().Single();
        Assert.Equal([RpcHeaders.CurrentVersion], Header(request, RpcHeaders.Version));
        Assert.Equal(pending.CorrelationId.ToByteArray(bigEndian: true), Header(request, RpcHeaders.CorrelationId));
        Assert.Equal(7, pending.CorrelationId.Version); // a UUIDv7
        Assert.Equal(web.Inbox!.Id.ToByteArray(bigEndian: true), Header(request, RpcHeaders.ReplyTo));
        Assert.Equal(pending.Deadline.ToUnixTimeMilliseconds(), ReservedHeaders.ExpiryOf(request.Headers)); // TTL = timeout, exactly
        Assert.Equal(Start.AddSeconds(30), pending.Deadline);
        Assert.Equal("SKU-0001", Encoding.UTF8.GetString(request.Key!));

        await _host.AnswerAsync(responder, responder.PollOk());
        Assert.Equal("member", (await pending.Reply).Ok().QuotedBy);

        var reply = (await _host.TopicAsync(InboxNames.Topic(web.Inbox.Id))).Records().Single();
        Assert.Equal(pending.CorrelationId.ToByteArray(bigEndian: true), reply.Key);
        Assert.Equal(pending.CorrelationId.ToByteArray(bigEndian: true), Header(reply, RpcHeaders.CorrelationId));
        Assert.Equal(Responder, Encoding.UTF8.GetString(Header(reply, RpcHeaders.RepliedBy)));
        Assert.Equal([(byte)ReplyStatus.Ok], Header(reply, RpcHeaders.Status));
        Assert.Equal([RpcHeaders.CurrentVersion], Header(reply, RpcHeaders.Version));
    }

    [Fact]
    public async Task A_request_to_a_queue_keeps_its_lane_and_its_pointer_carries_the_correlation_id()
    {
        var declared = await _host.ExchangeAsync(c => c.HandleAsync(new DeclareQueue("price-requests", Config: TestConfigs.Small(), Lanes: new LaneWeights(3, 2, 1))));
        Assert.True(declared.IsSuccess);
        await _host.CreateGroupAsync("pricing", queues: ["price-requests"]);
        var responder = await _host.JoinAsync("pricing");
        var web = await _host.AttachAsync("web-1");
        var normal = await web.AskAsync(new RequestTarget.Queue("price-requests"), "SKU-0001", TimeSpan.FromSeconds(30));
        var urgent = await web.AskAsync(new RequestTarget.Queue("price-requests"), "SKU-0002", TimeSpan.FromSeconds(30), options: new SendOptions(RequestLane.High));

        var pointers = (await _host.TopicAsync(ExchangeNames.QueueTopic("price-requests"))).Records();
        Assert.Equal([normal.CorrelationId, urgent.CorrelationId], pointers.Select(p => RpcHeaders.CorrelationOf(p.Headers)!.Value));
        Assert.Equal([PriorityLane.Normal, PriorityLane.High], pointers.Select(p => ReservedHeaders.LaneOf(p.Headers)));

        var deliveries = responder.PollOk();
        Assert.Equal(["SKU-0002", "SKU-0001"], (await Task.WhenAll(deliveries.Select(async d => (await _host.OpenAsync(responder, d)).Request.Sku)))); // the high lane first
        using var opened = await _host.OpenAsync(responder, deliveries[0]);
        Assert.Equal((urgent.CorrelationId, web.Inbox!.Id, urgent.Deadline), (opened.CorrelationId, opened.ReplyTo, opened.Deadline!.Value));
        await _host.AnswerAsync(responder, deliveries);
        Assert.Equal("SKU-0001", (await normal.Reply).Ok().Sku);
        Assert.Equal("SKU-0002", (await urgent.Reply).Ok().Sku);
    }

    [Fact]
    public async Task A_request_to_an_exchange_is_routed_by_its_routing_key()
    {
        await _host.DeclareExchangeAsync("pricing-x", ExchangeType.Direct);
        await _host.DeclareQueueAsync("eu-pricing");
        await _host.BindQueueAsync("pricing-x", "eu-pricing", ExchangeTestKit.Key("eu"));
        await _host.CreateGroupAsync("eu-responders", queues: ["eu-pricing"]);
        var responder = await _host.JoinAsync("eu-responders");
        var web = await _host.AttachAsync("web-1");

        var pending = await web.AskAsync(new RequestTarget.Exchange("pricing-x", "eu"), "SKU-0001", TimeSpan.FromSeconds(30));
        await _host.AnswerAsync(responder, responder.PollOk(), "eu");
        Assert.Equal("eu", (await pending.Reply).Ok().QuotedBy);

        var unroutable = await web.SendAsync<PriceQuery, PriceQuote>(new RequestTarget.Exchange("pricing-x", "us"), new PriceQuery("SKU-0002", 1), TimeSpan.FromSeconds(30), Caller);
        Assert.Equal(RequestErrorCode.PublishFailed, unroutable.Err().Code); // routed nowhere: refused at once, not left to time out
        Assert.Equal(0, web.Waiting);
    }

    [Fact]
    public async Task Producers_may_not_set_the_reserved_rpc_headers()
    {
        await _host.CreateTopicAsync("t", 1);
        await _host.DeclareQueueAsync("q");
        foreach (var name in new[] { RpcHeaders.Version, RpcHeaders.CorrelationId, RpcHeaders.ReplyTo, RpcHeaders.RepliedBy, RpcHeaders.Status, "__rpc.anything" })
        {
            var forged = new AppendRecord(null, [1], Headers: [new RecordHeader(name, new byte[16])]);
            var published = await _host.Get<MessageBroker>().PublishAsync("t", [forged]);
            Assert.Equal(PublishErrorCode.ReservedHeader, published.Error.Code);
            Assert.Contains("'__rpc.'", published.Error.Message);
            var routed = await _host.ExchangeAsync(c => c.HandleAsync(new PublishToExchange("", "q", forged)));
            Assert.Equal(ExchangeErrorCode.ReservedHeader, routed.Error.Code);
        }

        Assert.Empty((await _host.TopicAsync("t")).Records());
    }

    [Fact]
    public async Task An_expired_request_is_dead_lettered_EXPIRED_and_never_handled_and_its_caller_times_out()
    {
        await _host.CreateTopicAsync("price-requests", 1);
        await _host.CreateGroupAsync("pricing", topics: ["price-requests"]);
        var responder = await _host.JoinAsync("pricing");
        var web = await _host.AttachAsync("web-1");
        var pending = await web.AskAsync(new RequestTarget.Topic("price-requests"), "SKU-0001", TimeSpan.FromMinutes(1));

        _time.Advance(Tick); // the responders were busy until the deadline
        Assert.Equal(RequestErrorCode.TimedOut, (await pending.Reply.WaitAsync(TimeSpan.FromSeconds(10))).Err().Code);
        Assert.Empty(responder.PollOk()); // never handled
        var runtime = _host.Get<GroupCoordinator>().Running.Single();
        await runtime.PumpDeadLettersAsync();

        var letter = Assert.Single(await _host.LettersAsync("pricing", "price-requests"));
        Assert.Equal(FailureKind.Expired, letter.Reason);
        Assert.Equal(pending.CorrelationId, RpcHeaders.CorrelationOf(letter.Original.Headers));
        Assert.Equal(0, _host.Rpc().DeadLetterReplies); // the caller timed out at the same instant: no error reply
        Assert.Equal(RequestCodes.TimedOut, Assert.Single(await _host.RequestEndsAsync()).EndCode);
    }

    [Fact]
    public async Task A_send_is_refused_with_a_typed_error_for_a_bad_timeout_target_or_lane_and_nothing_is_published()
    {
        await _host.CreateTopicAsync("t", 1);
        var web = await _host.AttachAsync("web-1");

        async Task<RequestErrorCode> Refused(RequestTarget target, TimeSpan timeout, SendOptions? options = null) =>
            (await web.SendAsync<PriceQuery, PriceQuote>(target, new PriceQuery("SKU", 1), timeout, Caller, options)).Err().Code;

        var topic = new RequestTarget.Topic("t");
        Assert.Equal(RequestErrorCode.InvalidTimeout, await Refused(topic, TimeSpan.Zero));
        Assert.Equal(RequestErrorCode.InvalidTimeout, await Refused(topic, TimeSpan.FromSeconds(-1)));
        Assert.Equal(RequestErrorCode.InvalidTimeout, await Refused(topic, TimeSpan.FromTicks(1)));
        Assert.Equal(RequestErrorCode.InvalidTimeout, await Refused(topic, RequestReplyOptions.DefaultMaxTimeout + TimeSpan.FromMilliseconds(1)));
        Assert.Equal(RequestErrorCode.InvalidTimeout, await Refused(topic, Timeout.InfiniteTimeSpan));
        Assert.Equal(RequestErrorCode.TargetNotFound, await Refused(new RequestTarget.Topic("missing"), TimeSpan.FromSeconds(1)));
        Assert.Equal(RequestErrorCode.TargetNotFound, await Refused(new RequestTarget.Topic(RequestCancellations.TopicName), TimeSpan.FromSeconds(1)));
        Assert.Equal(RequestErrorCode.TargetNotFound, await Refused(new RequestTarget.Queue("missing"), TimeSpan.FromSeconds(1)));
        Assert.Equal(RequestErrorCode.TargetNotFound, await Refused(new RequestTarget.Exchange("missing", "k"), TimeSpan.FromSeconds(1)));
        Assert.Equal(RequestErrorCode.TargetNotFound, await Refused(new RequestTarget.Exchange("", "t"), TimeSpan.FromSeconds(1)));
        Assert.Equal(RequestErrorCode.PublishFailed, await Refused(topic, TimeSpan.FromSeconds(1), new SendOptions(RequestLane.High)));

        Assert.Empty((await _host.TopicAsync("t")).Records());
        Assert.Null(web.Inbox); // nothing was sent, so no inbox was created
        Assert.Equal(0, web.Waiting);
        Assert.Equal(0, web.Counts.Registered);

        Assert.True((await web.SendAsync<PriceQuery, PriceQuote>(topic, new PriceQuery("SKU", 1), RequestReplyOptions.DefaultMaxTimeout, Caller)).IsSuccess); // the maximum itself is allowed
    }

    [Fact]
    public async Task The_app_requester_sends_through_the_default_instance_and_a_cancelled_token_gives_a_typed_Cancelled()
    {
        await _host.CreateTopicAsync("price-requests", 1);
        await _host.CreateGroupAsync("pricing", topics: ["price-requests"]);
        var responder = await _host.JoinAsync("pricing");

        Task<Crossdock.Kernel.Result<PriceQuote, RequestError>> answered;
        await using (var scope = _host.Scope(Caller))
        {
            answered = scope.Get<IRequester>().RequestAsync<PriceQuery, PriceQuote>(
                new RequestTarget.Topic("price-requests"), new PriceQuery("SKU-0001", 4), TimeSpan.FromSeconds(30));
            IReadOnlyList<GroupDelivery> batch;
            while ((batch = responder.PollOk()).Count == 0)
                await Task.Delay(TimeSpan.FromMilliseconds(1), TimeProvider.System); // the request is sent in the background of RequestAsync
            await _host.AnswerAsync(responder, batch);
        }

        Assert.Equal(5.00m, (await answered.WaitAsync(TimeSpan.FromSeconds(10))).Ok().UnitPrice);
        var instance = Assert.Single(_host.Rpc().Instances);
        Assert.Equal(_host.Rpc().DefaultInstanceId, instance.InstanceId);

        using var cancel = new CancellationTokenSource();
        await using (var scope = _host.Scope(Caller))
        {
            var pending = scope.Get<IRequester>().RequestAsync<PriceQuery, PriceQuote>(new RequestTarget.Topic("price-requests"), new PriceQuery("SKU-0002", 1), TimeSpan.FromSeconds(30), cancellationToken: cancel.Token);
            await cancel.CancelAsync();
            var error = (await pending.WaitAsync(TimeSpan.FromSeconds(10))).Err();
            Assert.Equal(RequestErrorCode.Cancelled, error.Code);
        }

        await WaitForAsync(async () => (await _host.RequestEndsAsync()).Count == 1);
        var end = Assert.Single(await _host.RequestEndsAsync());
        Assert.Equal((RequestCodes.Cancelled, Caller), (end.EndCode, end.Actor));
    }

    private static async Task WaitForAsync(Func<Task<bool>> condition)
    {
        for (var i = 0; i < 500; i++)
        {
            if (await condition())
                return;
            await Task.Delay(TimeSpan.FromMilliseconds(10), TimeProvider.System);
        }

        Assert.Fail("The condition was not met.");
    }
}
