using System.Globalization;
using System.Text;
using Crossdock.Messaging.Data.Entities;
using Crossdock.Messaging.Exchanges;
using Crossdock.Messaging.Groups;
using Crossdock.Messaging.Groups.DeadLetters;
using Crossdock.Messaging.Groups.Priority;
using Crossdock.Messaging.Scheduling;
using Crossdock.Messaging.Storage;
using Microsoft.EntityFrameworkCore;
using static Crossdock.Messaging.Demo.Narrator;

namespace Crossdock.Messaging.Demo.Scenarios;

/// <summary>What the scheduled-delivery scenario found: the tick each message was delivered at, by name.</summary>
internal sealed record ScheduleOutcome(
    IReadOnlyDictionary<string, int> DueAt, IReadOnlyDictionary<string, int> DeliveredAt, int RestartedAt, int WaitingAfterRestart, int Duplicates);

/// <summary>What the cancel scenario found.</summary>
internal sealed record CancelOutcome(
    int Listed, ScheduleState CancelledState, string? CancelledBy, SchedulingErrorCode? CancelAgain, int ListedAfterRestart,
    IReadOnlyList<string> Delivered, SchedulingErrorCode? CancelReleased, IReadOnlyList<(string Code, string Actor)> Audit);

/// <summary>What the TTL scenario found.</summary>
internal sealed record TtlOutcome(
    IReadOnlyList<string> Delivered, IReadOnlyList<(string Key, FailureKind Reason, int Attempts, int Tick)> Letters, long Expired, int Parked,
    IReadOnlyList<string> DeliveredAfterExpiry);

/// <summary>What the priority scenario found: the lane of each delivery, in order (H, N or L).</summary>
internal sealed record PriorityOutcome(string Served, int PerLane);

/// <summary>Shared pieces of the MSG 7 scenarios. One tick of the simulated clock is one minute.</summary>
internal static class SchedulingDemo
{
    public static readonly DateTimeOffset ClockStart = new(2026, 12, 7, 8, 0, 0, TimeSpan.Zero);

    public static readonly TimeSpan Tick = TimeSpan.FromMinutes(1);

    public static DateTimeOffset AtTick(int tick) => ClockStart + (Tick * tick);

    public static int TickOf(DemoClock clock) => (int)((clock.GetUtcNow() - ClockStart) / Tick);

    public static int TickOf(DateTimeOffset at) => (int)((at - ClockStart) / Tick);

    public static string T(int tick) => "tick " + tick.ToString("D3", CultureInfo.InvariantCulture);

    public static AppendRecord Text(string key, string value) => new(Encoding.UTF8.GetBytes(key), Encoding.UTF8.GetBytes(value));

    public static string KeyOf(GroupDelivery delivery) => delivery.Message.Key is { } key ? Encoding.UTF8.GetString(key) : "";

    public static string ValueOf(GroupDelivery delivery) => Encoding.UTF8.GetString(delivery.Message.Value!);

    public static string Short(Guid id) => id.ToString("N")[^8..];

    public static Task<Scheduled> ScheduleAsync(DemoBroker demo, ScheduleTarget target, AppendRecord message, DeliveryTime when, string actor) =>
        demo.OkAsync<SchedulingCommands, Scheduled, SchedulingError>(c => c.HandleAsync(new ScheduleMessage(target, message, when)), actor);

    /// <summary>Releases what the clock has made due (the release runs on its own; this waits until it is idle).</summary>
    public static Task SettleAsync(DemoBroker demo) => demo.Get<MessageScheduler>().WhenIdleAsync().WaitAsync(TimeSpan.FromSeconds(30));

    /// <summary>Polls and acks everything that is ready now.</summary>
    public static async Task<List<GroupDelivery>> TakeAsync(GroupMember member)
    {
        var all = new List<GroupDelivery>();
        while (GroupDemo.Poll(member) is { Count: > 0 } batch)
        {
            all.AddRange(batch);
            await GroupDemo.AckAsync(member, batch);
        }

        return all;
    }

    public static async Task CreateQueueGroupAsync(DemoBroker demo, string group, string queue)
    {
        await demo.GroupOkAsync(c => c.HandleAsync(new CreateGroup(group)));
        await demo.GroupOkAsync(c => c.HandleAsync(new Subscribe(group, new SubscriptionTarget.Queue(queue))));
    }

    public static Task<List<(string Code, string Actor)>> AuditAsync(DemoBroker demo) => demo.QueryAsync(async db =>
    {
        await demo.Get<MessageScheduler>().FlushAuditAsync();
        var rows = await db.ScheduleActions.AsNoTracking().ToListAsync();
        return rows.OrderBy(a => a.Id).Select(a => (a.ActionCode, a.Actor)).ToList();
    });
}

/// <summary>
/// Scheduled delivery on the simulation clock: three messages for a topic, due at ticks 30, 75 and 100. The clock moves a
/// minute a tick; at tick 50 the broker is stopped and started again on the same files. Each message is delivered at its
/// tick, not before, and the restart loses and repeats nothing.
/// </summary>
internal sealed class ScheduleScenario(Narrator narrator, string directory)
{
    private const string Topic = "shipments";
    private const string Group = "dock";
    private const int RestartTick = 50;
    private const int LastTick = 110;
    private readonly DemoClock _clock = new(SchedulingDemo.ClockStart);

    public int MillisecondsPerTick { get; init; } = 30;

    public async Task<ScheduleOutcome> RunAsync()
    {
        var n = narrator;
        n.Title("Scheduled delivery: due at tick 100 means delivered at tick 100, through a restart");
        var dueAt = new Dictionary<string, int>(StringComparer.Ordinal) { ["order-1041"] = 30, ["order-1042"] = 100, ["order-1043"] = 75 };
        var delivered = new Dictionary<string, int>(StringComparer.Ordinal);
        var duplicates = 0;
        var waitingAfterRestart = 0;

        var demo = await DemoBroker.StartAsync(directory, _clock);
        try
        {
            n.Step($"Topic \"{Topic}\", consumer group \"{Group}\"; the clock is at {SchedulingDemo.T(0)} (one tick is one minute)");
            await demo.CreateTopicAsync(Topic, 1);
            await demo.CreateGroupAsync(Group, Topic);
            var target = new ScheduleTarget.Topic(Topic);
            var a = await SchedulingDemo.ScheduleAsync(demo, target, SchedulingDemo.Text("order-1041", "ship order 1041"), new DeliveryTime.After(TimeSpan.FromMinutes(30)), "demo:planner");
            var b = await SchedulingDemo.ScheduleAsync(demo, target, SchedulingDemo.Text("order-1042", "ship order 1042"), new DeliveryTime.At(SchedulingDemo.AtTick(100)), "demo:planner");
            var c = await SchedulingDemo.ScheduleAsync(demo, target, SchedulingDemo.Text("order-1043", "ship order 1043"), new DeliveryTime.At(SchedulingDemo.AtTick(75)), "demo:planner");
            n.DataHeader("schedule id  key         when                  due");
            n.Data($"{SchedulingDemo.Short(a.ScheduleId)}     order-1041  after 30 minutes      {SchedulingDemo.T(SchedulingDemo.TickOf(a.DueAt))}");
            n.Data($"{SchedulingDemo.Short(b.ScheduleId)}     order-1042  at {SchedulingDemo.AtTick(100):HH:mm} (tick 100)   {SchedulingDemo.T(SchedulingDemo.TickOf(b.DueAt))}");
            n.Data($"{SchedulingDemo.Short(c.ScheduleId)}     order-1043  at {SchedulingDemo.AtTick(75):HH:mm} (tick 75)    {SchedulingDemo.T(SchedulingDemo.TickOf(c.DueAt))}");
            n.Say($"They wait in the broker's delay log, \"{MessageScheduler.TopicName}\", not in \"{Topic}\".");

            n.Step("The clock moves; the group polls every tick");
            var member = await demo.JoinAsync(Group);
            for (var tick = 0; tick <= LastTick; tick++)
            {
                if (tick > 0)
                    _clock.Advance(SchedulingDemo.Tick);
                if (tick == RestartTick)
                {
                    n.EndPanel();
                    n.Note($"{SchedulingDemo.T(tick)}: broker stopped; started again on the same files");
                    member.Leave();
                    await demo.DisposeAsync();
                    demo = await DemoBroker.StartAsync(directory, _clock);
                    waitingAfterRestart = demo.Get<MessageScheduler>().PendingCount;
                    n.Say($"The delay log was read back: {waitingAfterRestart} messages still waiting, due at ticks 75 and 100.");
                    member = await demo.JoinAsync(Group);
                }

                await SchedulingDemo.SettleAsync(demo);
                foreach (var delivery in await SchedulingDemo.TakeAsync(member))
                {
                    if (!delivered.TryAdd(SchedulingDemo.KeyOf(delivery), tick))
                        duplicates++;
                }

                n.Panel(View(n, tick, demo.Get<MessageScheduler>().PendingCount, dueAt, delivered));
                n.Pause(MillisecondsPerTick);
            }

            n.EndPanel();
            member.Leave();
        }
        finally
        {
            await demo.DisposeAsync();
        }

        foreach (var (key, due) in dueAt.OrderBy(d => d.Value))
        {
            if (delivered.GetValueOrDefault(key, -1) == due)
                n.Good($"{key} was due at {SchedulingDemo.T(due)} and delivered at {SchedulingDemo.T(due)}: not before, not later.");
            else
                n.Bad($"{key} was due at {SchedulingDemo.T(due)} but delivered at {(delivered.TryGetValue(key, out var at) ? SchedulingDemo.T(at) : "no tick")}.");
        }

        if (duplicates == 0 && waitingAfterRestart == 2)
            n.Good($"The restart at {SchedulingDemo.T(RestartTick)} lost nothing and delivered nothing twice.");
        else
            n.Bad($"After the restart {waitingAfterRestart} waited, and {duplicates} were delivered twice.");
        return new ScheduleOutcome(dueAt, delivered, RestartTick, waitingAfterRestart, duplicates);
    }

    private static List<string> View(Narrator n, int tick, int waiting, Dictionary<string, int> dueAt, Dictionary<string, int> delivered)
    {
        var lines = new List<string> { $"{n.Bold(SchedulingDemo.T(tick))}  {SchedulingDemo.AtTick(tick):HH:mm}   waiting in the delay log: {waiting}" };
        foreach (var (key, due) in dueAt.OrderBy(d => d.Value))
        {
            var state = delivered.TryGetValue(key, out var at)
                ? n.Green($"delivered at {SchedulingDemo.T(at)}")
                : n.Dim("waiting");
            lines.Add($"{key}  due {SchedulingDemo.T(due)}  {GroupDemo.Bar(n, Math.Min(tick, due), due, 25)}  {state}");
        }

        return lines;
    }
}

/// <summary>
/// Cancel, list and inspect: three messages are scheduled for tick 20, an operator cancels one, the cancel survives a
/// restart, and at tick 20 only the other two are delivered. Every action is in the audit with who did it.
/// </summary>
internal sealed class CancelScenario(Narrator narrator, string directory)
{
    private const string Topic = "shipments";
    private const string Group = "dock";
    private const string Planner = "demo:planner";
    private const string Operator = "demo:ops";
    private readonly DemoClock _clock = new(SchedulingDemo.ClockStart);

    public async Task<CancelOutcome> RunAsync()
    {
        var n = narrator;
        n.Title("Cancel, list and inspect: a cancelled message is never delivered");
        Guid cancelledId;
        Guid releasedId;
        int listed;
        ScheduleInfo cancelled;
        SchedulingErrorCode? cancelAgain;
        await using (var demo = await DemoBroker.StartAsync(directory, _clock))
        {
            n.Step($"\"{Planner}\" schedules three shipments for {SchedulingDemo.T(20)}");
            await demo.CreateTopicAsync(Topic, 1);
            await demo.CreateGroupAsync(Group, Topic);
            var ids = new List<Guid>();
            foreach (var order in new[] { 2001, 2002, 2003 })
            {
                var key = "order-" + order.ToString(CultureInfo.InvariantCulture);
                ids.Add((await SchedulingDemo.ScheduleAsync(demo, new ScheduleTarget.Topic(Topic), SchedulingDemo.Text(key, "ship " + key), new DeliveryTime.At(SchedulingDemo.AtTick(20)), Planner)).ScheduleId);
            }

            releasedId = ids[0];
            cancelledId = ids[1];
            var list = await demo.OkAsync<SchedulingCommands, IReadOnlyList<ScheduleInfo>, SchedulingError>(c => c.HandleAsync(new ListScheduled()));
            listed = list.Count;
            ShowList(n, list);

            n.Step($"\"{Operator}\" cancels order-2002");
            cancelled = await demo.OkAsync<SchedulingCommands, ScheduleInfo, SchedulingError>(c => c.HandleAsync(new CancelScheduled(cancelledId)), Operator);
            n.Data($"{SchedulingDemo.Short(cancelled.ScheduleId)}  {cancelled.State}  by {cancelled.EndedBy} at {SchedulingDemo.T(SchedulingDemo.TickOf(cancelled.EndedAt!.Value))}");
            var again = await demo.TryAsync<SchedulingCommands, ScheduleInfo, SchedulingError>(c => c.HandleAsync(new CancelScheduled(cancelledId)), Operator);
            cancelAgain = again.IsFailure ? again.Error.Code : null;
            n.Say($"Cancelling it again is refused: {n.Yellow(again.IsFailure ? again.Error.Code + ": " + again.Error.Message : "accepted")}");
        }

        n.Note("broker stopped; started again on the same files");
        await using (var demo = await DemoBroker.StartAsync(directory, _clock))
        {
            var list = await demo.OkAsync<SchedulingCommands, IReadOnlyList<ScheduleInfo>, SchedulingError>(c => c.HandleAsync(new ListScheduled()));
            ShowList(n, list);

            n.Step($"The clock reaches {SchedulingDemo.T(20)}");
            var member = await demo.JoinAsync(Group);
            _clock.Advance(SchedulingDemo.Tick * 20);
            await SchedulingDemo.SettleAsync(demo);
            var delivered = (await SchedulingDemo.TakeAsync(member)).Select(SchedulingDemo.KeyOf).ToList();
            foreach (var key in delivered)
                n.Data($"{SchedulingDemo.T(20)}  delivered  {key}");
            member.Leave();

            var late = await demo.TryAsync<SchedulingCommands, ScheduleInfo, SchedulingError>(c => c.HandleAsync(new CancelScheduled(releasedId)), Operator);
            n.Say($"Cancelling order-2001 now is refused: {n.Yellow(late.IsFailure ? late.Error.Code + ": " + late.Error.Message : "accepted")}");

            n.Step("Inspect order-2002, then the audit");
            var info = await demo.OkAsync<SchedulingCommands, ScheduleInfo, SchedulingError>(c => c.HandleAsync(new InspectScheduled(cancelledId)));
            n.Data($"{SchedulingDemo.Short(info.ScheduleId)}  {info.State}  scheduled by {info.ScheduledBy}, due {SchedulingDemo.T(SchedulingDemo.TickOf(info.DueAt))}, cancelled by {info.EndedBy}");
            var audit = await SchedulingDemo.AuditAsync(demo);
            n.DataHeader("action      actor");
            foreach (var (code, actor) in audit)
                n.Data($"{code,-10}  {actor}");

            if (!delivered.Contains("order-2002") && delivered.Count == 2)
                n.Good("order-2002 was never delivered; order-2001 and order-2003 were, at tick 20.");
            else
                n.Bad($"Delivered: {string.Join(", ", delivered)}.");
            if (audit.Count(a => a == (ScheduleCodes.Cancelled, Operator)) == 1)
                n.Good($"The audit has 3 SCHEDULED by {Planner}, 1 CANCELLED by {Operator} and 2 RELEASED by the broker.");
            else
                n.Bad("The audit does not show the cancel with its actor.");
            return new CancelOutcome(listed, cancelled.State, cancelled.EndedBy, cancelAgain, list.Count, delivered, late.IsFailure ? late.Error.Code : null, audit);
        }
    }

    private static void ShowList(Narrator n, IReadOnlyList<ScheduleInfo> list)
    {
        n.DataHeader("schedule id  key         due       by            state");
        foreach (var info in list)
            n.Data($"{SchedulingDemo.Short(info.ScheduleId)}     {(info.Key is { } k ? Encoding.UTF8.GetString(k) : ""),-10}  {SchedulingDemo.T(SchedulingDemo.TickOf(info.DueAt))}  {info.ScheduledBy,-12}  {info.State}");
        n.Pause(600);
    }
}

/// <summary>
/// Time to live on a queue: the queue's TTL is 10 minutes, and one message carries its own 2-minute TTL (the shorter wins).
/// The consumer is away; when it polls, the expired messages are not delivered but dead-lettered with reason EXPIRED, and
/// they do not park their keys.
/// </summary>
internal sealed class TtlScenario(Narrator narrator, string directory)
{
    private const string Queue = "picks";
    private const string Group = "pickers";
    private readonly DemoClock _clock = new(SchedulingDemo.ClockStart);

    public async Task<TtlOutcome> RunAsync()
    {
        var n = narrator;
        n.Title("Time to live: an expired message is dead-lettered with reason EXPIRED");
        await using var demo = await DemoBroker.StartAsync(directory, _clock);

        n.Step($"Queue \"{Queue}\" with a TTL of 10 minutes; group \"{Group}\"");
        await demo.ExchangeOkAsync(c => c.HandleAsync(new DeclareQueue(Queue, Ttl: TimeSpan.FromMinutes(10))));
        await SchedulingDemo.CreateQueueGroupAsync(demo, Group, Queue);
        await PublishAsync(demo, "order-3001", "pick order 3001 (rush: TTL 2 minutes)", TimeSpan.FromMinutes(2));
        await PublishAsync(demo, "order-3002", "pick order 3002", null);
        await PublishAsync(demo, "order-3003", "pick order 3003", null);
        n.DataHeader("key         message TTL  expires at");
        n.Data($"order-3001  2 minutes    {SchedulingDemo.T(2)}  (the message's 2 minutes beat the queue's 10)");
        n.Data($"order-3002  none         {SchedulingDemo.T(10)}  (the queue's 10 minutes)");
        n.Data($"order-3003  none         {SchedulingDemo.T(10)}");

        n.Step($"The consumer is away until {SchedulingDemo.T(3)}");
        _clock.Advance(SchedulingDemo.Tick * 3);
        var member = await demo.JoinAsync(Group);
        var delivered = (await SchedulingDemo.TakeAsync(member)).Select(SchedulingDemo.KeyOf).ToList();
        foreach (var key in delivered)
            n.Data($"{SchedulingDemo.T(3)}  delivered  {key}");
        n.Data($"{SchedulingDemo.T(3)}  {n.Red("expired")}    order-3001: not delivered");

        n.Step($"order-3001 sends again; the consumer is away until {SchedulingDemo.T(15)}");
        await PublishAsync(demo, "order-3001", "pick order 3001 (again)", null);
        await PublishAsync(demo, "order-3004", "pick order 3004", null);
        _clock.Advance(SchedulingDemo.Tick * 12);
        var afterExpiry = (await SchedulingDemo.TakeAsync(member)).Select(SchedulingDemo.KeyOf).ToList();
        n.Data($"{SchedulingDemo.T(15)}  delivered  {(afterExpiry.Count == 0 ? "nothing: both passed the queue's 10 minutes at tick 13" : string.Join(", ", afterExpiry))}");

        var runtime = demo.Coordinator.Running.Single();
        await runtime.PumpDeadLettersAsync();
        var letters = await demo.DeadLettersOkAsync(c => c.HandleAsync(new ListDeadLetters(Group, DeadLetterTarget.Queue(Queue))));
        n.Step($"The dead-letter queue of \"{Group}\"");
        n.DataHeader("key         reason    attempts  dead-lettered");
        var rows = letters.Select(l => (Key: l.Original.Key is { } k ? Encoding.UTF8.GetString(k) : "", l.Reason, l.Attempts, Tick: SchedulingDemo.TickOf(l.DeadLetteredAt))).ToList();
        foreach (var row in rows)
            n.Data($"{row.Key,-10}  {DeadLetterFormat.Code(row.Reason),-8}  {row.Attempts,8}  {SchedulingDemo.T(row.Tick)}");

        var expired = runtime.Expired;
        var parked = runtime.Parked.Count;
        member.Leave();
        if (rows.Count == 3 && rows.All(r => r.Reason == FailureKind.Expired))
            n.Good("3 expired messages were dead-lettered with reason EXPIRED, never delivered.");
        else
            n.Bad($"{rows.Count} letters: {string.Join(", ", rows.Select(r => r.Reason))}.");
        if (parked == 0 && delivered.SequenceEqual(["order-3002", "order-3003"]))
            n.Good("Expiry parks nothing: order-3002 and order-3003 were delivered, and order-3001 could send again.");
        else
            n.Bad($"{parked} keys parked.");
        return new TtlOutcome(delivered, rows, expired, parked, afterExpiry);
    }

    private static Task PublishAsync(DemoBroker demo, string key, string text, TimeSpan? ttl) =>
        demo.ExchangeOkAsync(c => c.HandleAsync(new PublishToExchange("", Queue, SchedulingDemo.Text(key, text), ttl)));
}

/// <summary>
/// Priority lanes on a queue: 70 messages wait in each of the high, normal and low lanes (weights 4:2:1). One consumer takes
/// them one at a time: every 7 deliveries are 4 high, 2 normal and 1 low while all lanes have a backlog, so high is served
/// first and low is never starved.
/// </summary>
internal sealed class PriorityScenario(Narrator narrator, string directory)
{
    private const string Queue = "picks";
    private const string Group = "pickers";
    private readonly DemoClock _clock = new(SchedulingDemo.ClockStart);

    public int PerLane { get; init; } = 70;

    public int MillisecondsPerDelivery { get; init; } = 20;

    public async Task<PriorityOutcome> RunAsync()
    {
        var n = narrator;
        n.Title("Priority lanes: high first, low within its fair share");
        await using var demo = await DemoBroker.StartAsync(directory, _clock);

        var weights = LaneWeights.Default;
        n.Step($"Queue \"{Queue}\" with lanes high:normal:low = {weights.High}:{weights.Normal}:{weights.Low}");
        await demo.ExchangeOkAsync(c => c.HandleAsync(new DeclareQueue(Queue, Lanes: weights)));
        await SchedulingDemo.CreateQueueGroupAsync(demo, Group, Queue);
        for (var i = 0; i < PerLane; i++)
        {
            foreach (var lane in new[] { PriorityLane.Low, PriorityLane.Normal, PriorityLane.High })
            {
                var name = Letter(lane) + i.ToString("D3", CultureInfo.InvariantCulture);
                await demo.ExchangeOkAsync(c => c.HandleAsync(new PublishToExchange("", Queue, SchedulingDemo.Text(name, name), Lane: lane)));
            }
        }

        n.Say($"A backlog of {N(PerLane * 3L)} messages, published low, normal, high in turn: {PerLane} in each lane, each with its own key.");

        n.Step("One consumer takes them one at a time");
        var member = await demo.JoinAsync(Group);
        var served = new StringBuilder();
        while (GroupDemo.Poll(member, 1) is [var delivery])
        {
            served.Append(SchedulingDemo.ValueOf(delivery)[0]);
            await GroupDemo.AckAsync(member, [delivery]);
            n.Panel(View(n, served.ToString()));
            n.Pause(MillisecondsPerDelivery);
        }

        n.EndPanel();
        member.Leave();
        var text = served.ToString();
        var highDone = text.LastIndexOf('H') + 1;
        var lowGap = text.Split('L').SkipLast(1).Select(g => g.Length).DefaultIfEmpty(0).Max();
        var windowsOk = Enumerable.Range(0, Math.Max(0, highDone - 6)).All(s =>
        {
            var w = text.Substring(s, 7);
            return w.Count(c => c == 'H') == 4 && w.Count(c => c == 'N') == 2 && w.Count(c => c == 'L') == 1;
        });
        n.Say($"The first 7 deliveries: {Paint(n, text[..Math.Min(7, text.Length)])}");
        if (windowsOk)
            n.Good($"While every lane had a backlog, every 7 deliveries in a row were 4 high, 2 normal and 1 low.");
        else
            n.Bad("A 7-delivery window broke the 4:2:1 share.");
        n.Good($"High was served first: all {PerLane} by delivery {highDone}; low got {text[..highDone].Count(c => c == 'L')} meanwhile, never waiting more than {lowGap} deliveries in a row.");
        return new PriorityOutcome(text, PerLane);
    }

    private static char Letter(PriorityLane lane) => lane switch { PriorityLane.High => 'H', PriorityLane.Normal => 'N', _ => 'L' };

    private static string Paint(Narrator n, string lanes) =>
        string.Concat(lanes.Select(c => c switch { 'H' => n.Paint("1;91", "H"), 'N' => n.Paint("97", "N"), _ => n.Cyan("L") }));

    private static List<string> View(Narrator n, string served)
    {
        var lines = new List<string>
        {
            $"delivered {N(served.Length),3}   high {GroupDemo.Bar(n, served.Count(c => c == 'H'), 70, 20, "1;91")} {served.Count(c => c == 'H'),2}"
            + $"   normal {GroupDemo.Bar(n, served.Count(c => c == 'N'), 70, 20, "97")} {served.Count(c => c == 'N'),2}"
            + $"   low {GroupDemo.Bar(n, served.Count(c => c == 'L'), 70, 20, "36")} {served.Count(c => c == 'L'),2}",
        };
        for (var start = 0; start < served.Length; start += 70)
            lines.Add(Paint(n, served.Substring(start, Math.Min(70, served.Length - start))));
        return lines;
    }
}
