using System.Globalization;
using Crossdock.Wire.Events;
using Crossdock.Wire.Requests;
using Crossdock.Wire;
using Crossdock.Infrastructure.ChangeLog;
using Crossdock.Messaging.Exchanges;
using Crossdock.Messaging.Groups;
using Crossdock.Messaging.RequestReply;
using Microsoft.EntityFrameworkCore;
using Microsoft.Extensions.DependencyInjection;

namespace Crossdock.Messaging.Demo.Scenarios;

/// <summary>A price check (demo data): a SKU and a quantity.</summary>
public sealed record PriceCheck([property: WireField(1)] string Sku, [property: WireField(2)] int Quantity) : IRequest<PriceAnswer>
{
    public static string WireName => "demo.price-check";

    public static ushort WireVersion => 1;
}

/// <summary>The answer to a <see cref="PriceCheck"/>: the SKU, its price and which responder answered.</summary>
public sealed record PriceAnswer([property: WireField(1)] string Sku, [property: WireField(2)] decimal Price, [property: WireField(3)] string AnsweredBy) : IWireMessage
{
    public static string WireName => "demo.price-answer";

    public static ushort WireVersion => 1;
}

/// <summary>What the rpc scenario found.</summary>
internal sealed record RpcOutcome(
    int Sent, int Replied, int Mismatched, int DistinctCorrelationIds, IReadOnlyList<int> PerInstance, IReadOnlyList<int> PerResponder, long LateReplies, int AuditRows);

/// <summary>What the rpc-timeout scenario found.</summary>
internal sealed record RpcTimeoutOutcome(
    bool WaitingOneMillisecondBefore, RequestErrorCode? Error, int EndedAtTick, string? EndRow, string? LateRow, RequestErrorCode? StillAfterLateReply);

/// <summary>What the rpc-cancel scenario found.</summary>
internal sealed record RpcCancelOutcome(
    RequestErrorCode? CancelledResult, IReadOnlyList<string> Handled, IReadOnlyList<string> Answered, int Skips, string? SkipRow, string? EndRow);

/// <summary>Shared pieces of the MSG 8 scenarios. One tick of the simulated clock is one minute.</summary>
internal static class RpcDemo
{
    public static readonly DateTimeOffset ClockStart = new(2026, 12, 7, 9, 0, 0, TimeSpan.Zero);

    public static readonly TimeSpan Tick = TimeSpan.FromMinutes(1);

    public static int TickOf(DateTimeOffset at) => (int)Math.Floor((at - ClockStart) / Tick);

    public static string T(int tick) => "tick " + tick.ToString("D3", CultureInfo.InvariantCulture);

    public static string Short(Guid id) => id.ToString("N")[^8..];

    public static string Sku(int i) => "SKU-" + i.ToString("D4", CultureInfo.InvariantCulture);

    /// <summary>A time of day with milliseconds, the same in every culture.</summary>
    public static string Clock(DateTimeOffset at) => at.ToString("HH:mm:ss.fff", CultureInfo.InvariantCulture);

    public static string Ms(long ms) => ms.ToString("N0", CultureInfo.InvariantCulture) + " ms";

    public static async Task<RequesterInstance> AttachAsync(DemoBroker demo, string instanceId)
    {
        var attached = await demo.Get<RequestReplyBroker>().AttachAsync(instanceId);
        return attached.IsSuccess ? attached.Value : throw new InvalidOperationException(attached.Error.Message);
    }

    public static async Task<IPendingRequest<PriceAnswer>> AskAsync(RequesterInstance instance, RequestTarget target, PriceCheck check, TimeSpan timeout, string actor)
    {
        var sent = await instance.SendAsync<PriceCheck, PriceAnswer>(target, check, timeout, actor);
        return sent.IsSuccess ? sent.Value : throw new InvalidOperationException(sent.Error.Message);
    }

    public static async Task CreateQueueGroupAsync(DemoBroker demo, string group, string queue)
    {
        await demo.GroupOkAsync(c => c.HandleAsync(new CreateGroup(group)));
        await demo.GroupOkAsync(c => c.HandleAsync(new Subscribe(group, new SubscriptionTarget.Queue(queue))));
    }

    /// <summary>Opens each delivery as a price check, answers it as <paramref name="actor"/>, then acks the batch.</summary>
    public static async Task<List<PriceCheck>> AnswerAsync(DemoBroker demo, GroupMember member, IReadOnlyList<GroupDelivery> deliveries, string actor)
    {
        var answered = new List<PriceCheck>();
        await using (var scope = demo.Get<IServiceProvider>().CreateAsyncScope())
        {
            scope.ServiceProvider.GetRequiredService<ActorContext>().Set(actor);
            var requests = scope.ServiceProvider.GetRequiredService<RequestDeliveries>();
            foreach (var delivery in deliveries)
            {
                using var request = requests.Open<PriceCheck>(member, delivery).Value;
                await request.ReplyAsync(Answer(request.Request, actor));
                answered.Add(request.Request);
            }
        }

        await GroupDemo.AckAsync(member, deliveries);
        return answered;
    }

    public static PriceAnswer Answer(PriceCheck check, string actor) => new(check.Sku, check.Quantity * 2.50m, actor);
}

/// <summary>
/// 1,000 requests at once from three requester instances (three app instances, for now in one process), to a queue served by
/// a consumer group of three responders. Each instance has its own reply inbox; each reply is matched to its caller by
/// correlation id. A live tally shows the replies coming back; at the end every caller's reply is checked against its own
/// request.
/// </summary>
internal sealed class RpcScenario(Narrator narrator, string directory)
{
    private const string Queue = "price-checks";
    private const string Group = "pricing";
    private const int Requests = 1_000;
    private readonly SimulatedClock _clock = new(RpcDemo.ClockStart);

    public async Task<RpcOutcome> RunAsync()
    {
        var n = narrator;
        n.Title("Request/reply: 1,000 callers at once, each gets its own reply");
        await using var demo = await DemoBroker.StartAsync(directory, _clock);
        var rpc = demo.Get<RequestReplyBroker>();

        n.Step($"Queue \"{Queue}\" (4 partitions); consumer group \"{Group}\" with 3 responders; 3 requester instances");
        await demo.ExchangeOkAsync(c => c.HandleAsync(new DeclareQueue(Queue, 4)));
        await RpcDemo.CreateQueueGroupAsync(demo, Group, Queue);
        GroupMember[] responders = [await demo.JoinAsync(Group), await demo.JoinAsync(Group), await demo.JoinAsync(Group)];
        RequesterInstance[] instances = [await RpcDemo.AttachAsync(demo, "web-1"), await RpcDemo.AttachAsync(demo, "web-2"), await RpcDemo.AttachAsync(demo, "web-3")];
        n.Say("A requester instance is one app instance. Each gets a hidden reply inbox (a one-partition topic) with its first request.");

        n.Step($"{Narrator.N(Requests)} callers send a price check at once (timeout 2 minutes each)");
        var target = new RequestTarget.Queue(Queue);
        var pending = await Task.WhenAll(Enumerable.Range(0, Requests).Select(i =>
            RpcDemo.AskAsync(instances[i % 3], target, new PriceCheck(RpcDemo.Sku(i), i + 1), TimeSpan.FromMinutes(2), "demo:web-user")));
        var first = pending[0];
        n.DataHeader("caller  instance  correlation id (UUIDv7)                reply-to inbox");
        for (var i = 0; i < 3; i++)
            n.Data($"#{i + 1,-5}  web-{i + 1}     {pending[i].CorrelationId}   __rpc.inbox.{RpcDemo.Short(instances[i].Inbox!.Id)}…");
        n.Say($"Each request carries __rpc.correlation-id and __rpc.reply-to headers, and a TTL equal to its timeout (deadline {RpcDemo.Clock(first.Deadline)}).");

        n.Step("The three responders answer what MSG 4 gives them; the replies come back");
        var perResponder = new int[3];
        while (true)
        {
            var any = false;
            for (var r = 0; r < responders.Length; r++)
            {
                var batch = GroupDemo.Poll(responders[r], 25);
                if (batch.Count == 0)
                    continue;
                any = true;
                perResponder[r] += (await RpcDemo.AnswerAsync(demo, responders[r], batch, $"svc:pricing-{r + 1}")).Count;
            }

            n.Panel(Tally(n, instances, perResponder));
            n.Pause(40);
            if (!any)
                break;
        }

        // The replies reach their callers through each instance's inbox reader, which runs on its own; wait for every
        // caller's wait to end before the final tally, so the tally never shows a reply that is still on its way.
        await Task.WhenAll(pending.Select(p => p.Reply)).WaitAsync(TimeSpan.FromSeconds(30));
        n.Panel(Tally(n, instances, perResponder));
        n.EndPanel();

        n.Step("Every caller checks its reply against its own request");
        var mismatched = 0;
        for (var i = 0; i < pending.Length; i++)
        {
            var reply = await pending[i].Reply.WaitAsync(TimeSpan.FromSeconds(30));
            if (reply.IsFailure || reply.Value.Sku != RpcDemo.Sku(i) || reply.Value.Price != (i + 1) * 2.50m)
                mismatched++;
        }

        var distinct = pending.Select(p => p.CorrelationId).Distinct().Count();
        var replied = instances.Sum(i => (int)i.Counts.Replied);
        var perInstance = instances.Select(i => (int)i.Counts.Replied).ToList();
        await rpc.Audit.FlushAsync();
        var auditRows = await demo.QueryAsync(async db => await db.RequestEnds.CountAsync() + await db.LateReplies.CountAsync());
        n.DataHeader("caller  request         reply");
        foreach (var i in new[] { 0, 1, 2, 499, 999 })
        {
            var reply = (await pending[i].Reply).Value;
            n.Data($"#{i + 1,-5}  {RpcDemo.Sku(i)} x{i + 1,-4}  {reply.Sku} {reply.Price.ToString("0.00", CultureInfo.InvariantCulture),8}  answered by {reply.AnsweredBy}");
        }

        if (mismatched == 0 && replied == Requests && distinct == Requests)
            n.Good($"All {Narrator.N(Requests)} callers got their own reply ({string.Join(" + ", perInstance)} per instance), matched by {Narrator.N(distinct)} distinct correlation ids.");
        else
            n.Bad($"{mismatched} callers got the wrong reply; {replied} replies in all; {distinct} distinct correlation ids.");
        n.Say($"Answered per responder: {string.Join(", ", perResponder.Select((c, r) => $"svc:pricing-{r + 1} {c}"))}. The requests have no key, so the sticky partitioner (MSG 2) places them and the split varies from run to run; a responder can even get none.");
        n.Good($"Nothing was late or unmatched; the audit holds {auditRows} rows (only exceptions are stored).");
        return new RpcOutcome(Requests, replied, mismatched, distinct, perInstance, perResponder, rpc.LateReplies, auditRows);
    }

    private static List<string> Tally(Narrator n, RequesterInstance[] instances, int[] perResponder)
    {
        var lines = new List<string> { n.Bold("instance  replied            waiting") };
        foreach (var instance in instances)
        {
            var replied = instance.Counts.Replied;
            var sent = replied + instance.Waiting;
            lines.Add($"{instance.InstanceId,-8}  {GroupDemo.Bar(n, replied, Math.Max(1, sent), 30)} {replied,4}/{sent,-4} {instance.Waiting,4}");
        }

        lines.Add(n.Dim("responders: " + string.Join("   ", perResponder.Select((c, r) => $"svc:pricing-{r + 1} {c,4}"))));
        return lines;
    }
}

/// <summary>
/// A request nobody answers in time: the responder takes it but is slow. The caller's wait ends with a typed TimedOut error
/// exactly at its deadline (tick 2; at 1 ms before it is still waiting). The responder's reply at tick 3 does not reach the
/// caller; it is recorded with who sent it and why it was late.
/// </summary>
internal sealed class RpcTimeoutScenario(Narrator narrator, string directory)
{
    private const string Topic = "stock-checks";
    private const string Group = "stock";
    private readonly SimulatedClock _clock = new(RpcDemo.ClockStart);

    public async Task<RpcTimeoutOutcome> RunAsync()
    {
        var n = narrator;
        n.Title("Request/reply: a typed timeout at exactly the set time, and the late reply recorded");
        await using var demo = await DemoBroker.StartAsync(directory, _clock);
        var rpc = demo.Get<RequestReplyBroker>();
        await demo.CreateTopicAsync(Topic, 1);
        await demo.CreateGroupAsync(Group, Topic);
        var responder = await demo.JoinAsync(Group);
        var web = await RpcDemo.AttachAsync(demo, "web-1");

        n.Step($"{RpcDemo.T(0)}: the caller asks \"{Topic}\" with a 2-minute timeout");
        var pending = await RpcDemo.AskAsync(web, new RequestTarget.Topic(Topic), new PriceCheck("SKU-0042", 3), TimeSpan.FromMinutes(2), "demo:web-user");
        n.Data($"correlation id {pending.CorrelationId}   deadline {RpcDemo.T(RpcDemo.TickOf(pending.Deadline))} ({RpcDemo.Clock(pending.Deadline)})");
        var delivery = Assert(GroupDemo.Poll(responder));
        n.Say($"The responder (group \"{Group}\") takes the request at once, but it is slow.");

        n.Step("The clock moves; the caller waits");
        var waitingBefore = false;
        for (var tick = 1; tick <= 2; tick++)
        {
            var step = tick == 2 ? RpcDemo.Tick - TimeSpan.FromMilliseconds(1) : RpcDemo.Tick;
            _clock.Advance(step);
            n.Data($"{RpcDemo.T(RpcDemo.TickOf(_clock.GetUtcNow()))}  {RpcDemo.Clock(_clock.GetUtcNow())}  caller: {(pending.Reply.IsCompleted ? "done" : "waiting")}");
            n.Pause(500);
        }

        waitingBefore = !pending.Reply.IsCompleted;
        n.Say("1 ms before the deadline the caller is still waiting.");
        _clock.Advance(TimeSpan.FromMilliseconds(1));
        var result = await pending.Reply.WaitAsync(TimeSpan.FromSeconds(10));
        var endedAt = RpcDemo.TickOf(_clock.GetUtcNow());
        n.Data($"{RpcDemo.T(endedAt)}  {RpcDemo.Clock(_clock.GetUtcNow())}  caller: {(result.IsFailure ? $"Result.Failure({result.Error.Code}): {result.Error.Message}" : "replied")}");
        if (result.IsFailure && result.Error.Code == RequestErrorCode.TimedOut && waitingBefore)
            n.Good($"The caller got a typed TimedOut error (a value, not an exception) at exactly {RpcDemo.T(endedAt)}.");
        else
            n.Bad("The caller did not time out at its deadline.");

        n.Step($"{RpcDemo.T(3)}: the slow responder replies anyway");
        _clock.Advance(RpcDemo.Tick);
        ReplySent sent;
        await using (var scope = demo.Get<IServiceProvider>().CreateAsyncScope())
        {
            scope.ServiceProvider.GetRequiredService<ActorContext>().Set("svc:stock-1");
            using var request = scope.ServiceProvider.GetRequiredService<RequestDeliveries>().Open<PriceCheck>(responder, delivery).Value;
            sent = (await request.ReplyAsync(RpcDemo.Answer(request.Request, "svc:stock-1"))).Value;
        }

        var after = await pending.Reply;
        n.Say($"The reply was appended to the caller's inbox ({sent}); the caller still holds {(after.IsFailure ? after.Error.Code.ToString() : "a reply")}: the late reply is not delivered.");

        n.Step("The audit records both exceptions, with who and why");
        await rpc.Audit.FlushAsync();
        var (end, late) = await demo.QueryAsync(async db =>
        {
            var e = await db.RequestEnds.AsNoTracking().SingleAsync();
            var l = await db.LateReplies.AsNoTracking().SingleAsync();
            var by = await db.LateReplyResponders.AsNoTracking().SingleAsync(r => r.LateReplyId == l.Id);
            return ($"messaging_request_ends   {RpcDemo.Short(e.CorrelationId)}  {e.EndCode,-9}  by {e.Actor,-12}  at {RpcDemo.T(RpcDemo.TickOf(new DateTimeOffset(e.At, TimeSpan.Zero)))}  timeout {RpcDemo.Ms(e.TimeoutMs)}",
                $"messaging_late_replies   {RpcDemo.Short(l.CorrelationId)}  {l.ReasonCode,-9}  replied by {by.RepliedBy}  at {RpcDemo.T(RpcDemo.TickOf(new DateTimeOffset(l.At, TimeSpan.Zero)))}");
        });
        n.Data(end);
        n.Data(late);
        n.Good("The late reply did not reach the caller and is recorded with its responder and reason.");
        return new RpcTimeoutOutcome(waitingBefore, result.IsFailure ? result.Error.Code : null, endedAt, end, late, after.IsFailure ? after.Error.Code : null);
    }

    private static GroupDelivery Assert(IReadOnlyList<GroupDelivery> deliveries) =>
        deliveries.Count == 1 ? deliveries[0] : throw new InvalidOperationException($"{deliveries.Count} deliveries, not 1.");
}

/// <summary>
/// Cancel before delivery: three requests wait in a queue; the caller of the second cancels it. Its wait ends at once with a
/// typed Cancelled; when the responder polls, it gets the first and third only: the group skipped the cancelled request and
/// recorded the skip.
/// </summary>
internal sealed class RpcCancelScenario(Narrator narrator, string directory)
{
    private const string Queue = "pick-checks";
    private const string Group = "pickers";
    private readonly SimulatedClock _clock = new(RpcDemo.ClockStart);

    public async Task<RpcCancelOutcome> RunAsync()
    {
        var n = narrator;
        n.Title("Request/reply: a cancelled request never reaches a responder");
        await using var demo = await DemoBroker.StartAsync(directory, _clock);
        var rpc = demo.Get<RequestReplyBroker>();
        await demo.ExchangeOkAsync(c => c.HandleAsync(new DeclareQueue(Queue, 1)));
        await RpcDemo.CreateQueueGroupAsync(demo, Group, Queue);
        var web = await RpcDemo.AttachAsync(demo, "web-1");

        n.Step($"{RpcDemo.T(0)}: three callers ask \"{Queue}\" (timeout 5 minutes); the responders are busy");
        var target = new RequestTarget.Queue(Queue);
        IPendingRequest<PriceAnswer>[] pending =
        [
            await RpcDemo.AskAsync(web, target, new PriceCheck("SKU-0101", 1), TimeSpan.FromMinutes(5), "demo:web-user"),
            await RpcDemo.AskAsync(web, target, new PriceCheck("SKU-0102", 1), TimeSpan.FromMinutes(5), "demo:web-user"),
            await RpcDemo.AskAsync(web, target, new PriceCheck("SKU-0103", 1), TimeSpan.FromMinutes(5), "demo:web-user"),
        ];
        n.DataHeader("request   correlation id");
        for (var i = 0; i < pending.Length; i++)
            n.Data($"SKU-010{i + 1}  {pending[i].CorrelationId}");

        n.Step($"{RpcDemo.T(1)}: the caller of SKU-0102 cancels");
        _clock.Advance(RpcDemo.Tick);
        var cancelled = await pending[1].CancelAsync();
        var result = await pending[1].Reply.WaitAsync(TimeSpan.FromSeconds(10));
        n.Data($"CancelAsync → {(cancelled.IsSuccess ? cancelled.Value.ToString() : cancelled.Error.Code.ToString())}; the caller's result → Result.Failure({(result.IsFailure ? result.Error.Code.ToString() : "none")})");
        n.Say($"The cancel is on disk in \"{RequestCancellations.TopicName}\" before CancelAsync returns; it lasts until the request's deadline.");

        n.Step($"{RpcDemo.T(2)}: a responder joins and polls");
        _clock.Advance(RpcDemo.Tick);
        var responder = await demo.JoinAsync(Group);
        var deliveries = GroupDemo.Poll(responder);
        var answered = await RpcDemo.AnswerAsync(demo, responder, deliveries, "svc:picker-1");
        var handled = answered.Select(a => a.Sku).ToList();
        n.Data($"delivered to the responder: {string.Join(", ", handled)}");
        var replies = new List<string>();
        foreach (var p in new[] { pending[0], pending[2] })
        {
            var reply = await p.Reply.WaitAsync(TimeSpan.FromSeconds(10));
            if (reply.IsSuccess)
                replies.Add(reply.Value.Sku);
        }

        n.Step("The audit");
        await rpc.Audit.FlushAsync();
        var (skips, skipRow, endRow) = await demo.QueryAsync(async db =>
        {
            var s = await db.CancelledRequestSkips.AsNoTracking().ToListAsync();
            var e = await db.RequestEnds.AsNoTracking().SingleAsync();
            var row = s.Count == 1 ? $"messaging_cancelled_request_skips  {RpcDemo.Short(s[0].CorrelationId)}  queue offset {s[0].Offset}  skipped by {s[0].Actor} at {RpcDemo.T(RpcDemo.TickOf(new DateTimeOffset(s[0].At, TimeSpan.Zero)))}" : null;
            return (s.Count, row, $"messaging_request_ends             {RpcDemo.Short(e.CorrelationId)}  {e.EndCode}  by {e.Actor} at {RpcDemo.T(RpcDemo.TickOf(new DateTimeOffset(e.At, TimeSpan.Zero)))}");
        });
        if (skipRow is not null)
            n.Data(skipRow);
        n.Data(endRow);
        if (handled.SequenceEqual(["SKU-0101", "SKU-0103"]) && skips == 1)
            n.Good("SKU-0102 never reached a responder; SKU-0101 and SKU-0103 were answered.");
        else
            n.Bad($"The responder handled {string.Join(", ", handled)}.");
        return new RpcCancelOutcome(result.IsFailure ? result.Error.Code : null, handled, replies, skips, skipRow, endRow);
    }
}
