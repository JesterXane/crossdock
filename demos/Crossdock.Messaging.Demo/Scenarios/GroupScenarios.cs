using System.Diagnostics;
using System.Globalization;
using System.Text;
using Crossdock.Messaging.Autoscaling;
using Crossdock.Messaging.Groups;
using Crossdock.Messaging.Storage;
using Crossdock.Messaging.Topics;
using static Crossdock.Messaging.Demo.Narrator;

namespace Crossdock.Messaging.Demo.Scenarios;

/// <summary>What the head-of-line scenario found. Times are simulated milliseconds since the member joined.</summary>
internal sealed record HeadOfLineOutcome(int FastKeys, int PerKey, long FastDoneMs, long SlowDoneMs, long SerialFastDoneMs, long Processed, long OutOfOrder, long Duplicated);

/// <summary>What the member-kill scenario found, for the in-process kill and for the killed process.</summary>
internal sealed record MemberKillOutcome(
    int Leased, int Acked, int Redelivered, bool ExactlyTheUnacked, int AckedRedelivered, int DeclaredDeadAtSecond,
    int ProcessLeased, int ProcessAcked, int ProcessRedelivered, bool ProcessExactlyTheUnacked, int ProcessAckedRedelivered);

/// <summary>What the cooperative rebalance scenario found. Times are simulated milliseconds.</summary>
internal sealed record RebalanceOutcome(int Partitions, IReadOnlyList<string> Moved, IReadOnlyList<string> Kept, long MaxMovedPauseMs, long MaxKeptGapMs, long TickMs);

/// <summary>What the split-while-consuming scenario found.</summary>
internal sealed record SplitConsumeOutcome(int Processed, int Expected, bool ChildrenToParentOwner, bool ChildBeforeParentDrained, long OutOfOrder, long Duplicated);

/// <summary>What the lag scenario found. Times are simulated seconds since the producer started.</summary>
internal sealed record LagSplitOutcome(AutoscaleReason Reason, double LoadRatio, double GrowthPerSecond, long Lag, long LimitPerSecond, int AboveSinceSecond, int SplitAtSecond, int Created);

/// <summary>Checks per-key order as deliveries are processed: each key's sequence numbers must come 0, 1, 2, ...</summary>
internal sealed class KeyOrder
{
    private readonly Dictionary<string, int> _next = [];

    public long OutOfOrder { get; private set; }

    public long Duplicated { get; private set; }

    public long Processed { get; private set; }

    public void Add(GroupDelivery delivery)
    {
        var (key, sequence) = DemoMessages.Parse(delivery.Message);
        var expected = _next.GetValueOrDefault(key);
        if (sequence < expected)
            Duplicated++;
        else if (sequence > expected)
            OutOfOrder++;
        _next[key] = Math.Max(expected, sequence + 1);
        Processed++;
    }
}

internal static class GroupDemo
{
    public static readonly DateTimeOffset ClockStart = new(2026, 12, 6, 9, 0, 0, TimeSpan.Zero);

    public static IReadOnlyList<GroupDelivery> Poll(GroupMember member, int max = 10_000)
    {
        var result = member.Poll(max);
        return result.IsSuccess ? result.Value : throw new InvalidOperationException(result.Error.Message);
    }

    public static async Task AckAsync(GroupMember member, IReadOnlyList<GroupDelivery> deliveries)
    {
        if (deliveries.Count == 0)
            return;
        var result = await member.AckAsync(deliveries);
        if (result.IsFailure)
            throw new InvalidOperationException(result.Error.Message);
    }

    public static string Bar(Narrator n, long value, long max, int width, string color = "32")
    {
        var filled = max == 0 ? 0 : (int)Math.Round(width * Math.Min(1.0, (double)value / max));
        return n.Paint(color, new string('#', filled)) + n.Dim(new string('.', width - filled));
    }

    public static string Seconds(long ms) => (ms / 1000.0).ToString("0.0", CultureInfo.InvariantCulture) + " s";
}

/// <summary>
/// Head-of-line blocking, gone: one partition holds key-0000, whose every message takes 5 s to process, and 999 fast keys.
/// A consumer group delivers one message per key at a time but many keys at once, so the fast keys finish while the slow key
/// crawls, and every key is processed in order. Runs on a simulated clock in 100 ms ticks.
/// </summary>
internal sealed class HeadOfLineScenario(Narrator narrator, string directory)
{
    private const long SlowMs = 5_000;
    private const long TickMs = 100;
    private readonly DemoClock _clock = new(GroupDemo.ClockStart);

    public int FastKeys { get; init; } = 999;

    public int PerKey { get; init; } = 5;

    /// <summary>Pause per simulated tick, in milliseconds at pace 1, so the recording shows the clock moving.</summary>
    public int MillisecondsPerTick { get; init; } = 15;

    public async Task<HeadOfLineOutcome> RunAsync()
    {
        var n = narrator;
        n.Title("Consumer groups: one slow key does not hold back 999 fast keys");
        await using var demo = await DemoBroker.StartAsync(directory, _clock);

        n.Step($"One partition, {N(FastKeys + 1)} keys, {PerKey} messages each");
        await demo.CreateTopicAsync("picks", 1);
        await demo.CreateGroupAsync("pickers", "picks");
        var topic = (await demo.Broker.GetTopicAsync("picks"))!;
        for (var seq = 0; seq < PerKey; seq++)
            await topic.PublishAsync([.. Enumerable.Range(0, FastKeys + 1).Select(k => DemoMessages.Message(k, seq))]);
        var slowKey = DemoMessages.Key(0);
        n.Say($"Topic \"picks\" has 1 partition with {N((FastKeys + 1) * PerKey)} messages, written in rounds: {slowKey} then key-0001..key-{FastKeys:D4}, {PerKey} times.");
        n.Say($"{n.Bold(slowKey)} is the slow key: each of its messages takes {GroupDemo.Seconds(SlowMs)} to process. Every other message takes no time.");
        var serialFastDone = PerKey * SlowMs;
        n.Say($"Read one at a time in offset order, the last fast message waits behind all {PerKey} slow ones: {n.Yellow(GroupDemo.Seconds(serialFastDone))}.");

        n.Step("Group \"pickers\" consumes: one message per key in flight, many keys at once");
        var member = await demo.JoinAsync("pickers");
        var order = new KeyOrder();
        var busy = new List<(long DoneAt, GroupDelivery Delivery)>();
        long now = 0;
        long? fastDone = null;
        long fastCount = 0;
        long slowCount = 0;
        var total = (FastKeys + 1) * PerKey;
        while (order.Processed < total && now < 10 * serialFastDone)
        {
            var done = busy.Where(b => b.DoneAt <= now).Select(b => b.Delivery).ToList();
            busy.RemoveAll(b => b.DoneAt <= now);
            foreach (var delivery in GroupDemo.Poll(member))
            {
                if (delivery.Message.Key is { } key && Encoding.UTF8.GetString(key) == slowKey)
                    busy.Add((now + SlowMs, delivery));
                else
                    done.Add(delivery);
            }

            foreach (var delivery in done)
            {
                order.Add(delivery);
                if (Encoding.UTF8.GetString(delivery.Message.Key!) == slowKey)
                    slowCount++;
                else
                    fastCount++;
            }

            await GroupDemo.AckAsync(member, done);
            if (fastDone is null && fastCount == (long)FastKeys * PerKey)
                fastDone = now;
            n.Panel(View(n, now, fastCount, fastDone, slowCount, busy.Count, order));
            n.Pause(MillisecondsPerTick);
            _clock.Advance(TimeSpan.FromMilliseconds(TickMs));
            now += TickMs;
        }

        var slowDone = now - TickMs;
        n.EndPanel();
        var fastDoneMs = fastDone ?? -1;
        if (fastDoneMs >= 0 && fastDoneMs < SlowMs)
            n.Good($"The {N(FastKeys)} fast keys finished at {n.Bold(GroupDemo.Seconds(fastDoneMs))}, before the slow key's first message ({GroupDemo.Seconds(SlowMs)}); serial: {GroupDemo.Seconds(serialFastDone)}.");
        else
            n.Bad($"The fast keys finished at {GroupDemo.Seconds(fastDoneMs)}.");
        n.Say($"The slow key finished at {GroupDemo.Seconds(slowDone)}: {PerKey} messages x {GroupDemo.Seconds(SlowMs)}, one after another, in order.");
        if (order is { OutOfOrder: 0, Duplicated: 0 } && order.Processed == total)
            n.Good($"{N(order.Processed)} messages processed, every key in order: 0 out of order, 0 duplicates.");
        else
            n.Bad($"{N(order.Processed)} of {N(total)} processed; {order.OutOfOrder} out of order, {order.Duplicated} duplicates.");
        member.Leave();
        return new HeadOfLineOutcome(FastKeys, PerKey, fastDoneMs, slowDone, serialFastDone, order.Processed, order.OutOfOrder, order.Duplicated);
    }

    private List<string> View(Narrator n, long now, long fast, long? fastDone, long slow, int slowInFlight, KeyOrder order)
    {
        var fastTotal = (long)FastKeys * PerKey;
        return
        [
            $"clock {n.Bold(GroupDemo.Seconds(now).PadLeft(6))}",
            $"fast keys ({N(FastKeys)})    {GroupDemo.Bar(n, fast, fastTotal, 40)}  {N(fast),5} / {N(fastTotal)}" + (fastDone is { } d ? n.Green($"   done at {GroupDemo.Seconds(d)}") : ""),
            $"slow key {DemoMessages.Key(0)}  {GroupDemo.Bar(n, slow, PerKey, 40, "33")}  {N(slow),5} / {N(PerKey)}" + (slowInFlight > 0 ? n.Yellow("   processing (5 s each)") : ""),
            n.Dim($"out of order: {order.OutOfOrder}   duplicates: {order.Duplicated}"),
        ];
    }
}

/// <summary>
/// Kill a member mid-batch. First in one process: member dock-a leases its partitions' messages, acks two in three and goes
/// silent; after the 45 s session timeout it is declared dead and dock-b gets exactly the unacked ones. Then for real: a
/// member process (which runs the broker too, as the module has no network protocol yet) is killed mid-batch; the broker
/// restarted on the same files redelivers exactly the unacked messages to a new member, and no acked one.
/// </summary>
internal sealed class MemberKillScenario(Narrator narrator, string directory)
{
    private readonly DemoClock _clock = new(GroupDemo.ClockStart);

    public int Messages { get; init; } = 600;

    /// <summary>Pause per simulated second while the session timeout runs, in milliseconds at pace 1.</summary>
    public int MillisecondsPerSecond { get; init; } = 40;

    public async Task<MemberKillOutcome> RunAsync()
    {
        var n = narrator;
        n.Title("Consumer groups: kill a member mid-batch, get exactly its unacked messages back");
        var inProcess = await InProcessAsync(Path.Combine(directory, "session"));
        var killed = await KilledProcessAsync(Path.Combine(directory, "process"));
        return inProcess with
        {
            ProcessLeased = killed.Leased,
            ProcessAcked = killed.Acked,
            ProcessRedelivered = killed.Redelivered,
            ProcessExactlyTheUnacked = killed.Exactly,
            ProcessAckedRedelivered = killed.AckedAgain,
        };
    }

    private async Task<MemberKillOutcome> InProcessAsync(string dir)
    {
        var n = narrator;
        Directory.CreateDirectory(dir);
        await using var demo = await DemoBroker.StartAsync(dir, _clock);
        n.Step($"Two members share \"shipments\" (2 partitions, {N(Messages)} messages)");
        var topic = await demo.CreateTopicAsync("shipments", 2);
        await demo.CreateGroupAsync("shippers", "shipments");
        await topic.PublishAsync([.. Enumerable.Range(0, Messages).Select(i => DemoMessages.Message(i, 0))]);
        var a = await demo.JoinAsync("shippers");
        var b = await demo.JoinAsync("shippers");
        var bOwn = GroupDemo.Poll(b);
        await GroupDemo.AckAsync(b, bOwn);
        var leased = GroupDemo.Poll(a);
        var acked = leased.Where(d => d.Offset % 3 != 0).ToList();
        await GroupDemo.AckAsync(a, acked);
        var unacked = leased.Except(acked).Select(d => (d.PartitionId, d.Offset)).ToHashSet();
        n.Say($"dock-b processes its partition: {N(bOwn.Count)} messages, all acked.");
        n.Say($"dock-a leases {n.Bold(N(leased.Count))} messages, acks {n.Bold(N(acked.Count))} of them (every offset not a multiple of 3), and goes silent:");
        n.Say($"{n.Bold(N(unacked.Count))} unacked messages are left, with holes between acked ones.");

        n.Step("The session timeout: dock-a sends nothing for 45 s");
        var runtime = demo.Coordinator.Find(a.GroupId)!;
        var second = 0;
        while (runtime.Members.Contains(a.Id) && second < 120)
        {
            _clock.Advance(TimeSpan.FromSeconds(1));
            second++;
            b.Heartbeat();
            await demo.Coordinator.TickAsync();
            n.Progress($"clock +{second,2} s   members: {string.Join(", ", runtime.Members.Select(m => m == a.Id ? "dock-a" : "dock-b"))}");
            n.Pause(MillisecondsPerSecond);
        }

        n.EndProgress();
        n.Alert("DEAD", $"dock-a missed its session timeout at +{second} s; its partition moves to dock-b.");

        n.Step("dock-b takes over");
        var redelivered = new List<GroupDelivery>();
        for (var batch = GroupDemo.Poll(b); batch.Count > 0; batch = GroupDemo.Poll(b))
        {
            redelivered.AddRange(batch);
            await GroupDemo.AckAsync(b, batch);
        }

        var got = redelivered.Select(d => (d.PartitionId, d.Offset)).ToHashSet();
        var ackedAgain = got.Intersect(acked.Select(d => (d.PartitionId, d.Offset))).Count();
        var exactly = got.SetEquals(unacked) && got.Count == redelivered.Count;
        n.Data($"unacked by dock-a   {N(unacked.Count),5}");
        n.Data($"redelivered to b    {N(redelivered.Count),5}   (attempt {string.Join(", ", redelivered.Select(d => d.Attempt).Distinct())})");
        n.Data($"acked, redelivered  {N(ackedAgain),5}");
        if (exactly && ackedAgain == 0)
            n.Good($"dock-b got exactly dock-a's {N(unacked.Count)} unacked messages: 0 missing, 0 duplicates of acked ones.");
        else
            n.Bad($"dock-b got {N(redelivered.Count)} messages; expected exactly {N(unacked.Count)}.");
        b.Leave();
        return new MemberKillOutcome(leased.Count, acked.Count, redelivered.Count, exactly, ackedAgain, second, 0, 0, 0, false, 0);
    }

    private async Task<(int Leased, int Acked, int Redelivered, bool Exactly, int AckedAgain)> KilledProcessAsync(string dir)
    {
        var n = narrator;
        Directory.CreateDirectory(dir);
        n.Step($"For real: a member process, killed mid-batch");
        await using (var setup = await DemoBroker.StartAsync(dir))
        {
            var topic = await setup.CreateTopicAsync(ChildMember.Topic, 3);
            await setup.CreateGroupAsync(ChildMember.Group, ChildMember.Topic);
            await topic.PublishAsync([.. Enumerable.Range(0, Messages).Select(i => DemoMessages.Message(i, 0))]);
        }

        n.Say($"\"{ChildMember.Topic}\" (3 partitions, {N(Messages)} messages), group \"{ChildMember.Group}\". The member process runs the broker too;");
        n.Say("it leases one batch, then acks every offset not a multiple of 3, one ack at a time, reporting each once it returns.");
        var delivered = new HashSet<(Guid, long)>();
        var acked = new HashSet<(Guid, long)>();
        using (var child = ChildMember.Start(dir))
        {
            n.Say($"Member process started (process {child.Id}).");
            while (child.StandardOutput.ReadLine() is { } line)
            {
                var parts = line.Split(' ');
                if (parts[0] == "waiting")
                    break;
                var position = (Guid.Parse(parts[1]), long.Parse(parts[2], CultureInfo.InvariantCulture));
                (parts[0] == "delivered" ? delivered : acked).Add(position);
                if (parts[0] == "ack" && acked.Count % 20 == 0)
                {
                    n.Progress($"leased {N(delivered.Count)}   acked {N(acked.Count)}");
                    n.Pause(10);
                }
            }

            child.Kill(entireProcessTree: true);
            child.WaitForExit();
        }

        n.Progress($"leased {N(delivered.Count)}   acked {N(acked.Count)}");
        n.EndProgress();
        var unacked = delivered.Except(acked).ToHashSet();
        n.Alert("KILLED", $"The member process is killed with {N(unacked.Count)} of its {N(delivered.Count)} leased messages unacked.");

        n.Step("Restart the broker on the same files; a new member joins");
        await using var demo = await DemoBroker.StartAsync(dir);
        var member = await demo.JoinAsync(ChildMember.Group);
        var redelivered = new List<GroupDelivery>();
        for (var batch = GroupDemo.Poll(member); batch.Count > 0; batch = GroupDemo.Poll(member))
        {
            redelivered.AddRange(batch);
            await GroupDemo.AckAsync(member, batch);
        }

        var got = redelivered.Select(d => (d.PartitionId, d.Offset)).ToHashSet();
        var ackedAgain = got.Intersect(acked).Count();
        var exactly = got.SetEquals(unacked) && got.Count == redelivered.Count;
        n.Say($"Read from __consumer_offsets: each partition's committed offset and the acked ranges above it.");
        n.Data($"unacked when killed   {N(unacked.Count),5}");
        n.Data($"redelivered           {N(redelivered.Count),5}");
        n.Data($"acked, redelivered    {N(ackedAgain),5}");
        if (exactly && ackedAgain == 0)
            n.Good($"Exactly the {N(unacked.Count)} unacked messages came back: 0 missing, 0 duplicates of acked ones.");
        else
            n.Bad($"{N(redelivered.Count)} came back; expected exactly {N(unacked.Count)}.");
        member.Leave();
        return (delivered.Count, acked.Count, redelivered.Count, exactly, ackedAgain);
    }
}

/// <summary>
/// The member process of the member-kill scenario: <c>child-member &lt;directory&gt;</c>. It starts the module on the
/// directory, joins the group, leases one batch (printing "delivered &lt;partition&gt; &lt;offset&gt;" for each), acks every
/// offset not a multiple of 3 one at a time (printing "ack &lt;partition&gt; &lt;offset&gt;" once each ack returned), prints
/// "waiting" and waits to be killed.
/// </summary>
internal static class ChildMember
{
    public const string Command = "child-member";
    public const string Topic = "returns";
    public const string Group = "returns-desk";

    public static int Run(string[] args)
    {
        if (args.Length != 2)
        {
            Console.Error.WriteLine($"usage: {Command} <directory>");
            return 2;
        }

        return RunAsync(args[1]).GetAwaiter().GetResult();
    }

    private static async Task<int> RunAsync(string directory)
    {
        var output = Console.Out;
        await using var demo = await DemoBroker.StartAsync(directory);
        var member = await demo.JoinAsync(Group);
        var batch = GroupDemo.Poll(member);
        foreach (var delivery in batch)
            output.WriteLine(string.Create(CultureInfo.InvariantCulture, $"delivered {delivery.PartitionId} {delivery.Offset}"));
        output.Flush();
        foreach (var delivery in batch.Where(d => d.Offset % 3 != 0))
        {
            await GroupDemo.AckAsync(member, [delivery]);
            output.WriteLine(string.Create(CultureInfo.InvariantCulture, $"ack {delivery.PartitionId} {delivery.Offset}"));
            output.Flush();
        }

        output.WriteLine("waiting");
        output.Flush();
        await Task.Delay(Timeout.Infinite);
        return 0;
    }

    public static Process Start(string directory)
    {
        var (fileName, prefix) = ChildWriter.SelfCommand();
        var start = new ProcessStartInfo(fileName)
        {
            RedirectStandardOutput = true,
            RedirectStandardError = true,
            UseShellExecute = false,
        };
        foreach (var argument in prefix)
            start.ArgumentList.Add(argument);
        start.ArgumentList.Add(Command);
        start.ArgumentList.Add(directory);
        return Process.Start(start) ?? throw new InvalidOperationException("The member process did not start.");
    }
}

/// <summary>
/// Cooperative rebalance: dock-a consumes all 6 partitions of "orders" with a steady producer; each message takes 300 ms.
/// dock-b joins: 3 partitions move. Each moved partition pauses only until dock-a's in-flight messages in it are acked;
/// the 3 partitions dock-a keeps never stop. Runs on a simulated clock in 100 ms ticks; the view shows each partition's
/// owner, state and processed count.
/// </summary>
internal sealed class CooperativeRebalanceScenario(Narrator narrator, string directory)
{
    private const long TickMs = 100;
    private const long WorkMs = 300;
    private readonly DemoClock _clock = new(GroupDemo.ClockStart);

    public int Partitions { get; init; } = 6;

    public long JoinAtMs { get; init; } = 3_000;

    public long RunMs { get; init; } = 7_000;

    public int MillisecondsPerTick { get; init; } = 60;

    public async Task<RebalanceOutcome> RunAsync()
    {
        var n = narrator;
        n.Title("Consumer groups: cooperative rebalance, only the moved partitions pause");
        await using var demo = await DemoBroker.StartAsync(directory, _clock);
        n.Step($"dock-a consumes \"orders\" ({Partitions} partitions); each message takes {WorkMs} ms");
        var topic = await demo.CreateTopicAsync("orders", Partitions);
        await demo.CreateGroupAsync("packers", "orders");
        var view = new PartitionView(n, topic);
        var a = await demo.JoinAsync("packers");
        var runtime = demo.Coordinator.Find(a.GroupId)!;
        GroupMember? b = null;
        n.Say($"A producer writes 60 messages every {TickMs} ms over 600 keys. dock-b joins at {GroupDemo.Seconds(JoinAtMs)}.");

        var busy = new List<(long DoneAt, GroupMember Member, GroupDelivery Delivery)>();
        var processed = topic.Layout.Active.ToDictionary(p => p.Id, _ => 0L);
        var lastDelivery = new Dictionary<Guid, long>();
        var keptGap = 0L;
        var seq = new int[600];
        var nextKey = 0;
        List<Guid> kept = [];
        List<Guid> moved = [];
        long now = 0;
        while (now <= RunMs)
        {
            await topic.PublishAsync([.. Enumerable.Range(0, 60).Select(_ =>
            {
                var k = nextKey++ % 600;
                return DemoMessages.Message(k, seq[k]++);
            })]);
            if (now == JoinAtMs)
            {
                var before = a.Assignment().Value.Owned;
                b = await demo.JoinAsync("packers");
                kept = [.. a.Assignment().Value.Owned];
                moved = [.. before.Except(kept)];
                n.EndPanel();
                n.Alert("JOIN", $"dock-b joins at {GroupDemo.Seconds(now)}: {string.Join(", ", moved.Select(view.Name).Order())} move to it; {string.Join(", ", kept.Select(view.Name).Order())} stay with dock-a.");
            }

            foreach (var member in new[] { a, b }.OfType<GroupMember>())
            {
                var done = busy.Where(x => x.Member == member && x.DoneAt <= now).Select(x => x.Delivery).ToList();
                busy.RemoveAll(x => x.Member == member && x.DoneAt <= now);
                await GroupDemo.AckAsync(member, done);
                foreach (var delivery in done)
                    processed[delivery.PartitionId]++;
                foreach (var delivery in GroupDemo.Poll(member, 200))
                {
                    busy.Add((now + WorkMs, member, delivery));
                    if (kept.Contains(delivery.PartitionId) && lastDelivery.TryGetValue(delivery.PartitionId, out var last) && now >= JoinAtMs)
                        keptGap = Math.Max(keptGap, now - last);
                    lastDelivery[delivery.PartitionId] = now;
                }
            }

            n.Panel(View(n, view, runtime, a, b, processed, now));
            n.Pause(MillisecondsPerTick);
            _clock.Advance(TimeSpan.FromMilliseconds(TickMs));
            now += TickMs;
        }

        n.EndPanel();
        var handoffs = runtime.Handoffs.Where(h => h.From == a.Id).ToList();
        var maxPause = handoffs.Count == 0 ? -1 : handoffs.Max(h => h.PauseMs);
        n.Step("What moved, and what paused");
        foreach (var h in handoffs.OrderBy(h => view.Name(h.PartitionId)))
            n.Data($"{view.Name(h.PartitionId),-4} dock-a -> dock-b   revoked at {GroupDemo.Seconds(h.RevokedAtMs - GroupDemo.ClockStart.ToUnixTimeMilliseconds())}, handed over at {GroupDemo.Seconds(h.HandedOverAtMs - GroupDemo.ClockStart.ToUnixTimeMilliseconds())}, paused {h.PauseMs} ms");
        if (handoffs.Count == moved.Count && maxPause <= WorkMs)
            n.Good($"Only the {moved.Count} moved partitions paused, each at most {maxPause} ms: until dock-a's in-flight messages in it were acked.");
        else
            n.Bad($"{handoffs.Count} handoffs, longest pause {maxPause} ms.");
        if (keptGap <= TickMs)
            n.Good($"The {kept.Count} partitions dock-a kept never stopped: a delivery every {TickMs} ms tick (longest gap {keptGap} ms).");
        else
            n.Bad($"A kept partition went {keptGap} ms without a delivery.");
        return new RebalanceOutcome(Partitions, [.. moved.Select(view.Name).Order()], [.. kept.Select(view.Name).Order()], maxPause, keptGap, TickMs);
    }

    private static List<string> View(Narrator n, PartitionView view, GroupRuntime runtime, GroupMember a, GroupMember? b, Dictionary<Guid, long> processed, long now)
    {
        var lines = new List<string> { $"clock {n.Bold(GroupDemo.Seconds(now).PadLeft(6))}" };
        var aAssign = a.Assignment().Value;
        var bAssign = b?.Assignment() is { IsSuccess: true } r ? r.Value : null;
        var max = Math.Max(1, processed.Values.Max());
        foreach (var id in processed.Keys.OrderBy(view.Name))
        {
            var (owner, state) = aAssign.Revoking.Contains(id) ? ("dock-a", n.Yellow("paused: handing over to dock-b"))
                : aAssign.Owned.Contains(id) ? ("dock-a", n.Green("consuming"))
                : bAssign?.Owned.Contains(id) == true ? ("dock-b", n.Green("consuming"))
                : ("-", n.Dim("unassigned"));
            lines.Add($"{view.Name(id),-4} {owner,-7} {GroupDemo.Bar(n, processed[id], max, 30, owner == "dock-b" ? "36" : "32")} {N(processed[id]),6}  {state}");
        }

        return lines;
    }
}

/// <summary>
/// Split while a group consumes: dock-a owns P0 and has leased its messages when P0 splits. The children wait until P0 is
/// fully acked, then go to dock-a (the parent's owner); dock-b keeps P1. Every key stays in order across the split.
/// </summary>
internal sealed class SplitWhileConsumingScenario(Narrator narrator, string directory)
{
    public int Keys { get; init; } = 200;

    public async Task<SplitConsumeOutcome> RunAsync()
    {
        var n = narrator;
        n.Title("Consumer groups: a partition splits while the group consumes it");
        await using var demo = await DemoBroker.StartAsync(directory);
        n.Step($"\"invoices\": 2 partitions, {N(Keys)} keys; members dock-a and dock-b");
        var topic = await demo.CreateTopicAsync("invoices", 2);
        await demo.CreateGroupAsync("billing", "invoices");
        var view = new PartitionView(n, topic);
        await topic.PublishAsync([.. Enumerable.Range(0, 2).SelectMany(seq => Enumerable.Range(0, Keys).Select(k => DemoMessages.Message(k, seq)))]);
        var a = await demo.JoinAsync("billing");
        var b = await demo.JoinAsync("billing");
        var runtime = demo.Coordinator.Find(a.GroupId)!;
        var parent = a.Assignment().Value.Owned.Single();
        string Who(string? id) => id == a.Id ? "dock-a" : id == b.Id ? "dock-b" : "-";
        void Owners(string when)
        {
            n.Say(when);
            n.DataHeader("partition  range        state                            owner");
            foreach (var p in topic.Layout.Partitions.OrderBy(p => view.Name(p.Id)))
            {
                var state = p.Seal is null ? "active" : runtime.Owners.ContainsKey(p.Id) ? "sealed, draining" : "sealed, drained";
                var owner = runtime.Owners.GetValueOrDefault(p.Id);
                var waiting = owner is null && p.Seal is null ? "waiting for its parent" : "";
                n.Data($"{view.Name(p.Id),-10} {PartitionView.Range(p.Range),-12} {state,-32} {(owner is null ? n.Dim(waiting == "" ? "-" : waiting) : Who(owner))}");
            }
        }

        var order = new KeyOrder();
        var leased = GroupDemo.Poll(a);
        n.Say($"dock-a owns {view.Name(parent)} and has leased {N(leased.Count)} of its messages; dock-b owns {view.Name(b.Assignment().Value.Owned.Single())}.");

        n.Step($"Split {view.Name(parent)} while its messages are in flight, and keep producing");
        var split = await demo.CommandAsync(c => c.HandleAsync(new SplitPartition("invoices", parent)));
        if (split.IsFailure)
            throw new InvalidOperationException(split.Error.Message);
        await topic.PublishAsync([.. Enumerable.Range(2, 2).SelectMany(seq => Enumerable.Range(0, Keys).Select(k => DemoMessages.Message(k, seq)))]);
        var children = split.Value.Created.Select(c => c.Id).ToList();
        var childEarly = GroupDemo.Poll(a).Any(d => children.Contains(d.PartitionId));
        Owners($"{view.Name(parent)} is sealed; new messages for its keys go to {string.Join(" and ", children.Select(view.Name))}. Nobody may read them yet:");

        n.Step($"dock-a acks {view.Name(parent)}'s messages; the children follow");
        foreach (var delivery in leased)
            order.Add(delivery);
        await GroupDemo.AckAsync(a, leased);
        foreach (var member in new[] { a, b })
        {
            for (var batch = GroupDemo.Poll(member); batch.Count > 0; batch = GroupDemo.Poll(member))
            {
                childEarly |= batch.Any(d => children.Contains(d.PartitionId)) && runtime.Owners.ContainsKey(parent);
                foreach (var delivery in batch)
                    order.Add(delivery);
                await GroupDemo.AckAsync(member, batch);
            }
        }

        Owners($"{view.Name(parent)} is drained, so its children went to its owner:");
        var toParentOwner = children.All(c => runtime.Owners.GetValueOrDefault(c) == a.Id);
        var expected = 4 * Keys;
        if (toParentOwner && !childEarly)
            n.Good($"{string.Join(" and ", children.Select(view.Name))} went to dock-a, the owner of {view.Name(parent)}, only once {view.Name(parent)} was fully acked.");
        else
            n.Bad("The children were handed out too early, or to another member.");
        if (order is { OutOfOrder: 0, Duplicated: 0 } && order.Processed == expected)
            n.Good($"{N(order.Processed)} messages processed across the split, every key in order: 0 out of order, 0 duplicates.");
        else
            n.Bad($"{N(order.Processed)} of {N(expected)}; {order.OutOfOrder} out of order, {order.Duplicated} duplicates.");
        return new SplitConsumeOutcome((int)order.Processed, expected, toParentOwner, childEarly, order.OutOfOrder, order.Duplicated);
    }
}

/// <summary>
/// Consumer lag as a split signal: "invoices" gets 150 msg/s while the "billing" group handles 30 msg/s, so its lag grows
/// 120 msg/s, above the 100 msg/s default limit. Write limits are out of reach, so only lag can split. Each simulated second
/// the scenario publishes, consumes, ticks the coordinator and runs one auto-scaler evaluation.
/// </summary>
internal sealed class LagSplitScenario(Narrator narrator, string directory)
{
    private readonly DemoClock _clock = new(GroupDemo.ClockStart);

    public int WrittenPerSecond { get; init; } = 150;

    public int ConsumedPerSecond { get; init; } = 30;

    public int MillisecondsPerSecond { get; init; } = 40;

    public async Task<LagSplitOutcome> RunAsync()
    {
        var n = narrator;
        n.Title("Consumer groups: a growing lag splits the partition");
        await using var demo = await DemoBroker.StartAsync(directory, _clock);
        var settings = AutoscaleSettings.Default with { SplitMessagesPerSecond = 1_000_000, SplitBytesPerSecond = 1_000_000_000 };
        n.Step($"\"invoices\" (1 partition): {WrittenPerSecond} msg/s in, group \"billing\" handles {ConsumedPerSecond} msg/s");
        var topic = await demo.CreateTopicAsync("invoices", 1, autoscale: settings);
        await demo.CreateGroupAsync("billing", "invoices");
        var member = await demo.JoinAsync("billing");
        var autoscaler = demo.Get<PartitionAutoscaler>();
        var signal = demo.Get<ConsumerLagSignal>();
        var partition = topic.Layout.Active[0].Id;
        n.Say($"Lag limit: {N(settings.SplitLagGrowthPerSecond)} msg/s of growth (the default), over a {settings.WindowMs / 1000} s window, held for {settings.SplitSustainMs / 1000} s.");
        n.Say("Write limits are set out of reach, so only the lag signal can split.");
        n.Say("Lag = messages written but not yet acked by the group.");

        n.Step("Each simulated second: publish, consume, one auto-scaler evaluation");
        AutoscaleDecision? decision = null;
        int? aboveSince = null;
        var second = 0;
        var seq = 0;
        while (decision is null && second < 300)
        {
            await topic.PublishAsync([.. Enumerable.Range(0, WrittenPerSecond).Select(k => DemoMessages.Message(k, seq))]);
            seq++;
            var batch = GroupDemo.Poll(member, ConsumedPerSecond);
            await GroupDemo.AckAsync(member, batch);
            await demo.Coordinator.TickAsync();
            await autoscaler.EvaluateAsync();
            decision = autoscaler.Decisions.FirstOrDefault(d => d.Topic == "invoices" && d.Action == AutoscaleAction.Split);
            var reading = signal.Last(partition);
            if (reading is not null && reading.GrowthPerSecond > reading.LimitPerSecond)
                aboveSince ??= second;
            if (reading is not null)
            {
                var ratio = reading.GrowthPerSecond / reading.LimitPerSecond;
                n.Panel([
                    $"second {n.Bold(second.ToString(CultureInfo.InvariantCulture).PadLeft(3))}   lag {N(reading.Lag),6} messages   growing {reading.GrowthPerSecond.ToString("0.0", CultureInfo.InvariantCulture),6} msg/s   ratio {(ratio >= 1 ? n.Yellow(ratio.ToString("0.00", CultureInfo.InvariantCulture)) : ratio.ToString("0.00", CultureInfo.InvariantCulture))}",
                    aboveSince is { } since ? n.Yellow($"above the limit since second {since}: {second - since} s of {settings.SplitSustainMs / 1000} s") : n.Dim("below the limit"),
                ]);
            }

            n.Pause(MillisecondsPerSecond);
            _clock.Advance(TimeSpan.FromSeconds(1));
            second++;
        }

        n.EndPanel();
        if (decision is null)
        {
            n.Bad("No split decision in 300 s.");
            return new LagSplitOutcome(AutoscaleReason.Cooldown, 0, 0, 0, 0, aboveSince ?? -1, -1, 0);
        }

        var last = signal.Last(partition)!;
        var splitAt = _clock.Seconds(decision.At);
        n.Alert("SPLIT", $"second {splitAt}: reason {decision.Reason}, lag load ratio {decision.LoadRatios[ConsumerLagSignal.SignalName].ToString("0.00", CultureInfo.InvariantCulture)}, {decision.Created.Count} children");
        n.Say(n.Dim("Decision detail, from the auto-scaler's decision log:"));
        foreach (var part in decision.Detail.Replace($"group {last.GroupId}", "group billing", StringComparison.Ordinal).Split(". ", StringSplitOptions.RemoveEmptyEntries))
            n.Data(part.TrimEnd('.') + ".");
        n.Good($"The lag grew {last.GrowthPerSecond.ToString("0.0", CultureInfo.InvariantCulture)} msg/s against the {N(last.LimitPerSecond)} msg/s limit for {settings.SplitSustainMs / 1000} s: the partition split, so more members can share the work.");
        return new LagSplitOutcome(decision.Reason, decision.LoadRatios[ConsumerLagSignal.SignalName], last.GrowthPerSecond, last.Lag, last.LimitPerSecond, aboveSince ?? -1, splitAt, decision.Created.Count);
    }
}
