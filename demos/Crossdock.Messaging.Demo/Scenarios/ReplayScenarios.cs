using System.Globalization;
using System.Text;
using Crossdock.Messaging.Data.Entities;
using Crossdock.Messaging.Groups;
using Crossdock.Messaging.Groups.DeadLetters;
using Crossdock.Messaging.Groups.Replay;
using Crossdock.Messaging.Groups.Retries;
using Crossdock.Messaging.Groups.Shadows;
using Crossdock.Messaging.Storage;
using Microsoft.EntityFrameworkCore;
using static Crossdock.Messaging.Demo.Narrator;

namespace Crossdock.Messaging.Demo.Scenarios;

/// <summary>What the rewind-to-a-time scenario found.</summary>
internal sealed record RewindTimeOutcome(
    int FirstPass, int Expected, int Redelivered, int StragglersSkipped, bool AllAtOrAfter, int StragglersAgain, int Duplicated);

/// <summary>What the rewind-across-a-split scenario found.</summary>
internal sealed record RewindSplitOutcome(int PartitionsRewound, int Redelivered, int FromParent, int FirstChildIndex, long OutOfOrder, int Duplicated);

/// <summary>What the start-position scenario found: what each new group read first, then of the next round.</summary>
internal sealed record StartPositionOutcome(int Earliest, int Latest, int Time, int EarliestNext, int LatestNext, int TimeNext, int Published);

/// <summary>What the shadow scenario found.</summary>
internal sealed record ShadowOutcome(
    int LiveProcessed, int ShadowProcessed, int ShadowFlagged, int ProductionWritesByShadow, int Matches, int Mismatches, string? MismatchLive,
    string? MismatchShadow, int Missing, int Extra, long LatencyMedianMs, bool PublishRefused, long ShipmentsFromShadow, bool CommandRefused,
    bool DrainWaited, int LeasesRevoked, bool PromotedIsShadow, bool OldMembersGone, int RedeliveredAfterPromotion, int ProcessedAfterPromotion,
    long ShipmentsAfterPromotion);

/// <summary>What the audit-trail scenario found: every group action and dead-letter action, with its actor.</summary>
internal sealed record ReplayAuditOutcome(
    IReadOnlyList<(string Code, string Actor)> Actions, IReadOnlyList<(string Code, string Actor)> DeadLetterActions, int RewindPartitions,
    int Supersedes, int Promotions);

/// <summary>Shared pieces of the MSG 6 scenarios.</summary>
internal static class ReplayDemo
{
    public static string Clock(DateTimeOffset at) => at.ToString("HH:mm:ss", CultureInfo.InvariantCulture);

    public static string Clock(long ms) => Clock(DateTimeOffset.FromUnixTimeMilliseconds(ms));

    public static string KeyOf(GroupDelivery delivery) => delivery.Message.Key is { } key ? Encoding.UTF8.GetString(key) : "";

    public static string Text(GroupDelivery delivery) => Encoding.UTF8.GetString(delivery.Message.Value!);

    public static int Sequence(GroupDelivery delivery)
    {
        var text = Text(delivery);
        return int.Parse(text.AsSpan(text.LastIndexOf(':') + 1), CultureInfo.InvariantCulture);
    }

    /// <summary>Polls and acks until nothing more is delivered; returns every delivery, in order.</summary>
    public static async Task<List<GroupDelivery>> DrainAsync(GroupMember member)
    {
        var all = new List<GroupDelivery>();
        for (var round = 0; round < 1_000; round++)
        {
            var batch = GroupDemo.Poll(member);
            if (batch.Count == 0)
                break;
            all.AddRange(batch);
            await GroupDemo.AckAsync(member, batch);
        }

        return all;
    }

    /// <summary>Messages delivered out of their key's sequence order (each key's sequence must go up).</summary>
    public static long OutOfOrder(IEnumerable<GroupDelivery> deliveries)
    {
        var last = new Dictionary<string, int>();
        long outOfOrder = 0;
        foreach (var delivery in deliveries)
        {
            var key = KeyOf(delivery);
            var sequence = Sequence(delivery);
            if (last.TryGetValue(key, out var previous) && sequence <= previous)
                outOfOrder++;
            last[key] = sequence;
        }

        return outOfOrder;
    }

    public static int Duplicated(IReadOnlyCollection<GroupDelivery> deliveries) =>
        deliveries.Count - deliveries.Select(d => (d.PartitionId, d.Offset)).Distinct().Count();

    public static Task<GroupRewound> RewindAsync(DemoBroker demo, string group, string topic, RewindTo to, string actor) =>
        demo.OkAsync<ReplayCommands, GroupRewound, ReplayError>(c => c.HandleAsync(new RewindGroup(group, new SubscriptionTarget.Topic(topic), to)), actor);

    public static string Short(Guid id) => id.ToString("N")[^6..];
}

/// <summary>
/// Rewind to a time: 20 keys a minute for 5 minutes in a 2-partition topic, all processed. Two stragglers arrive late in the
/// log, stamped by their producer before 09:03. The group is rewound to 09:03:00: each partition goes back to its first
/// message stamped at or after 09:03, and the stragglers after that point, stamped earlier and processed already, are skipped.
/// Exactly the 40 messages stamped at or after 09:03 are processed again.
/// </summary>
internal sealed class RewindTimeScenario(Narrator narrator, string directory)
{
    private const int Keys = 20;
    private const int Rounds = 5;
    private readonly DemoClock _clock = new(GroupDemo.ClockStart);

    public async Task<RewindTimeOutcome> RunAsync()
    {
        var n = narrator;
        n.Title("Replay: rewind a group to a time; late stragglers stamped earlier are skipped");
        await using var demo = await DemoBroker.StartAsync(directory, _clock);

        n.Step($"Topic \"orders\", 2 partitions: {Keys} keys, one round a minute for {Rounds} minutes");
        await demo.CreateTopicAsync("orders", 2);
        await demo.CreateGroupAsync("pickers", "orders");
        var topic = (await demo.Broker.GetTopicAsync("orders"))!;
        for (var round = 0; round < Rounds; round++)
        {
            await topic.PublishAsync([.. Enumerable.Range(0, Keys).Select(k => DemoMessages.Message(k, round))]);
            n.Data($"round {round}  {Keys} messages stamped {ReplayDemo.Clock(_clock.GetUtcNow())}");
            _clock.Advance(TimeSpan.FromMinutes(1));
        }

        n.Step("Group \"pickers\" processes them all");
        var member = await demo.JoinAsync("pickers");
        var first = await ReplayDemo.DrainAsync(member);
        n.Say($"{N(first.Count)} messages processed and acked.");

        var at = GroupDemo.ClockStart.AddMinutes(3);
        n.Step($"Two stragglers arrive late, stamped by their producer before {ReplayDemo.Clock(at)}");
        var stragglers = new[]
        {
            DemoMessages.Message(0, Rounds) with { Timestamp = at.AddSeconds(-30).ToUnixTimeMilliseconds() },
            DemoMessages.Message(1, Rounds) with { Timestamp = at.AddMilliseconds(-1).ToUnixTimeMilliseconds() },
        };
        foreach (var straggler in stragglers)
        {
            await topic.PublishAsync([straggler]);
            n.Data($"{Encoding.UTF8.GetString(straggler.Value!)}  written at {ReplayDemo.Clock(_clock.GetUtcNow())}, stamped {ReplayDemo.Clock(straggler.Timestamp!.Value)}.{(straggler.Timestamp.Value % 1000):D3}");
        }

        var late = await ReplayDemo.DrainAsync(member);
        n.Say($"{late.Count} more processed: {N(first.Count + late.Count)} in all. They are later in the log than round 3 but stamped before it.");

        n.Step($"Rewind \"pickers\" to {ReplayDemo.Clock(at)} (RewindGroup, as ops:alice)");
        var rewound = await ReplayDemo.RewindAsync(demo, "pickers", "orders", new RewindTo.Time(at), "ops:alice");
        n.DataHeader("partition   committed  ->  rewound to   stragglers skipped");
        foreach (var p in rewound.Outcome.Partitions)
            n.Data($"{ReplayDemo.Short(p.PartitionId),-9}   {p.FromCommitted,9}  ->  {p.ToOffset,10}   {p.StragglersSkipped,18}");
        var skipped = rewound.Outcome.Partitions.Sum(p => p.StragglersSkipped);
        n.Say("Each partition is reset in one atomic batch to __consumer_offsets; the rewind is audited with its actor.");

        n.Step("\"pickers\" processes again from there");
        var again = await ReplayDemo.DrainAsync(member);
        var atMs = at.ToUnixTimeMilliseconds();
        var expected = first.Count(d => d.Message.Timestamp >= atMs);
        var allAtOrAfter = again.All(d => d.Message.Timestamp >= atMs);
        var stragglersAgain = again.Count(d => ReplayDemo.Sequence(d) == Rounds);
        var duplicated = ReplayDemo.Duplicated(again);
        foreach (var round in again.GroupBy(ReplayDemo.Sequence).OrderBy(g => g.Key))
            n.Data($"round {round.Key}  {round.Count()} messages again (stamped {ReplayDemo.Clock(round.First().Message.Timestamp)})");
        if (again.Count == expected && allAtOrAfter && duplicated == 0)
            n.Good($"{n.Bold(N(again.Count))} messages processed again: exactly those stamped at or after {ReplayDemo.Clock(at)}, once each.");
        else
            n.Bad($"{again.Count} processed again; {expected} expected; all at or after: {allAtOrAfter}; duplicated {duplicated}.");
        if (skipped == stragglers.Length && stragglersAgain == 0)
            n.Good($"The {skipped} stragglers, stamped before {ReplayDemo.Clock(at)}, were skipped: not processed twice.");
        else
            n.Bad($"{skipped} stragglers skipped; {stragglersAgain} processed again.");

        member.Leave();
        return new RewindTimeOutcome(first.Count + late.Count, expected, again.Count, skipped, allAtOrAfter, stragglersAgain, duplicated);
    }
}

/// <summary>
/// Rewind across a split: one partition, 100 keys, processed; split into two children while the group runs; 200 more
/// messages, processed from the children. A rewind to earliest resets the parent and both children: the parent is processed
/// again first, all of it, and the children only once it is finished, so every key stays in order.
/// </summary>
internal sealed class RewindSplitScenario(Narrator narrator, string directory)
{
    private const int Keys = 100;
    private readonly DemoClock _clock = new(GroupDemo.ClockStart);

    public async Task<RewindSplitOutcome> RunAsync()
    {
        var n = narrator;
        n.Title("Replay: rewind across a split; the parent is replayed before its children, per-key order kept");
        await using var demo = await DemoBroker.StartAsync(directory, _clock);

        n.Step($"Topic \"invoices\", 1 partition: {Keys} keys x 2 messages, processed by \"billing\"");
        await demo.CreateTopicAsync("invoices", 1);
        await demo.CreateGroupAsync("billing", "invoices");
        var topic = (await demo.Broker.GetTopicAsync("invoices"))!;
        for (var seq = 0; seq < 2; seq++)
            await topic.PublishAsync([.. Enumerable.Range(0, Keys).Select(k => DemoMessages.Message(k, seq))]);
        var member = await demo.JoinAsync("billing");
        var before = await ReplayDemo.DrainAsync(member);
        var parent = topic.Layout.Active[0].Id;
        n.Say($"{before.Count} messages processed from partition {ReplayDemo.Short(parent)}.");

        n.Step($"Split {ReplayDemo.Short(parent)} into two children; 2 more messages per key go to the children");
        var split = await demo.CommandAsync(c => c.HandleAsync(new Topics.SplitPartition("invoices", parent)));
        if (split.IsFailure)
            throw new InvalidOperationException(split.Error.Message);
        for (var seq = 2; seq < 4; seq++)
            await topic.PublishAsync([.. Enumerable.Range(0, Keys).Select(k => DemoMessages.Message(k, seq))]);
        var children = topic.Layout.Active.Select(p => p.Id).ToList();
        n.Data($"{ReplayDemo.Short(parent)} (sealed)  ->  {string.Join("  ", children.Select(ReplayDemo.Short))}");
        var after = await ReplayDemo.DrainAsync(member);
        n.Say($"{after.Count} messages processed from the children: {N(before.Count + after.Count)} in all.");

        n.Step("Rewind \"billing\" to earliest (RewindGroup, as ops:alice)");
        var rewound = await ReplayDemo.RewindAsync(demo, "billing", "invoices", new RewindTo.Earliest(), "ops:alice");
        n.DataHeader("partition   committed  ->  rewound to");
        foreach (var p in rewound.Outcome.Partitions)
            n.Data($"{ReplayDemo.Short(p.PartitionId),-9}   {p.FromCommitted,9}  ->  {p.ToOffset,10}{(p.PartitionId == parent ? "   (parent)" : "   (child)")}");

        n.Step("\"billing\" processes everything again");
        var again = await ReplayDemo.DrainAsync(member);
        var fromParent = again.Count(d => d.PartitionId == parent);
        var firstChild = again.FindIndex(d => d.PartitionId != parent);
        var outOfOrder = ReplayDemo.OutOfOrder(again);
        var duplicated = ReplayDemo.Duplicated(again);
        n.Data($"deliveries 1-{fromParent}: parent {ReplayDemo.Short(parent)}");
        n.Data($"deliveries {firstChild + 1}-{again.Count}: children {string.Join(", ", children.Select(ReplayDemo.Short))}");
        if (rewound.Outcome.Partitions.Count == 3 && again.Count == before.Count + after.Count && firstChild == fromParent)
            n.Good($"{n.Bold(N(again.Count))} messages again: the parent's {fromParent} first, then the children's {again.Count - fromParent}.");
        else
            n.Bad($"{again.Count} again; first child delivery at {firstChild}; {fromParent} from the parent.");
        if (outOfOrder == 0 && duplicated == 0)
            n.Good("Every key's messages came in order (0, 1, 2, 3), none twice.");
        else
            n.Bad($"{outOfOrder} out of order, {duplicated} duplicated.");

        member.Leave();
        return new RewindSplitOutcome(rewound.Outcome.Partitions.Count, again.Count, fromParent, firstChild, outOfOrder, duplicated);
    }
}

/// <summary>
/// Start positions: a topic with 10,000 messages written over 10 minutes. Three new groups subscribe, each with a start:
/// earliest reads the whole history, latest reads nothing old, and a time (09:07) reads the last 3 minutes. Then all three
/// read the next round.
/// </summary>
internal sealed class StartPositionScenario(Narrator narrator, string directory)
{
    private const int Keys = 1_000;
    private const int Rounds = 10;
    private readonly DemoClock _clock = new(GroupDemo.ClockStart);

    public async Task<StartPositionOutcome> RunAsync()
    {
        var n = narrator;
        n.Title("Replay: a new subscriber starts at earliest, latest or a time");
        await using var demo = await DemoBroker.StartAsync(directory, _clock);

        n.Step($"Topic \"events\", 4 partitions: {N(Keys * Rounds)} messages, {N(Keys)} a minute for {Rounds} minutes");
        var topic = await demo.CreateTopicAsync("events", 4);
        for (var round = 0; round < Rounds; round++)
        {
            await topic.PublishAsync([.. Enumerable.Range(0, Keys).Select(k => DemoMessages.Message(k, round))]);
            _clock.Advance(TimeSpan.FromMinutes(1));
        }

        n.Say($"Stamped {ReplayDemo.Clock(GroupDemo.ClockStart)} to {ReplayDemo.Clock(GroupDemo.ClockStart.AddMinutes(Rounds - 1))}.");

        var at = GroupDemo.ClockStart.AddMinutes(7);
        n.Step($"Three new groups subscribe with a start position (as ops:bob)");
        var starts = new (string Group, RewindTo Start, string Label)[]
        {
            ("audit-history", new RewindTo.Earliest(), "earliest"),
            ("live-alerts", new RewindTo.Latest(), "latest"),
            ("since-0907", new RewindTo.Time(at), $"time {ReplayDemo.Clock(at)}"),
        };
        var members = new List<GroupMember>();
        foreach (var (group, start, label) in starts)
        {
            await demo.OkAsync<GroupCommands, GroupDefinition, GroupError>(c => c.HandleAsync(new CreateGroup(group)), "ops:bob");
            await demo.OkAsync<GroupCommands, GroupSubscriptionInfo, GroupError>(c => c.HandleAsync(new Subscribe(group, new SubscriptionTarget.Topic("events"), start)), "ops:bob");
            members.Add(await demo.JoinAsync(group));
            n.Data($"{group,-14} starts at {label}");
        }

        n.Step("Each reads what its start gives it");
        var first = new List<int>();
        foreach (var (member, (group, _, _)) in members.Zip(starts))
        {
            var read = await ReplayDemo.DrainAsync(member);
            first.Add(read.Count);
            var span = read.Count == 0 ? "nothing old" : $"rounds {read.Min(ReplayDemo.Sequence)}-{read.Max(ReplayDemo.Sequence)}";
            n.Data($"{group,-14} {N(read.Count),6} messages  ({span})");
        }

        n.Step($"One more round of {N(Keys)} is published; every group reads it");
        await topic.PublishAsync([.. Enumerable.Range(0, Keys).Select(k => DemoMessages.Message(k, Rounds))]);
        var next = new List<int>();
        foreach (var (member, (group, _, _)) in members.Zip(starts))
        {
            var read = await ReplayDemo.DrainAsync(member);
            next.Add(read.Count);
            n.Data($"{group,-14} {N(read.Count),6} new messages");
        }

        if (first.SequenceEqual([Keys * Rounds, 0, Keys * 3]) && next.All(c => c == Keys))
            n.Good($"Earliest read all {n.Bold(N(Keys * Rounds))}, latest none of the old ones, the time {N(Keys * 3)}; then each read the new {N(Keys)}.");
        else
            n.Bad($"Read {string.Join(", ", first)} then {string.Join(", ", next)}.");
        foreach (var member in members)
            member.Leave();
        return new StartPositionOutcome(first[0], first[1], first[2], next[0], next[1], next[2], Keys * Rounds);
    }
}

/// <summary>
/// A shadow group: "pricing" (v1) is live; "pricing-v2" (a rewrite) runs beside it as a shadow on the same messages. Each
/// handler records a result per message; a comparison by source position shows them matching but for one deliberate bug in
/// v2, with both values. The shadow's deliveries carry the flag, so its handler writes no production data; the one publish
/// v2 forgot to guard is refused, as is a command against the live group. Then v2 is promoted: the live group drains, and v2
/// takes its name and offsets and goes live.
/// </summary>
internal sealed class ShadowScenario(Narrator narrator, string directory)
{
    private const int Keys = 20;
    private const int PerKey = 10;
    private readonly DemoClock _clock = new(GroupDemo.ClockStart);

    private static decimal Amount(GroupDelivery d) =>
        (int.Parse(ReplayDemo.KeyOf(d).AsSpan(4), CultureInfo.InvariantCulture) + 1) * (ReplayDemo.Sequence(d) + 1) * 1.25m;

    private static string V1(GroupDelivery d) => "total=" + Amount(d).ToString("F2", CultureInfo.InvariantCulture);

    /// <summary>v2 is v1 rewritten, with one bug: it rounds key-0007's fourth order to whole units.</summary>
    private static string V2(GroupDelivery d) =>
        Text(d) == "key-0007:3" ? "total=" + Math.Round(Amount(d)).ToString("F0", CultureInfo.InvariantCulture) : V1(d);

    private static string Text(GroupDelivery d) => ReplayDemo.Text(d);

    public async Task<ShadowOutcome> RunAsync()
    {
        var n = narrator;
        n.Title("Replay: a shadow group runs beside the live one, is compared, then promoted");
        await using var demo = await DemoBroker.StartAsync(directory, _clock);
        await demo.CreateTopicAsync("orders", 2);
        var shipments = await demo.CreateTopicAsync("shipments", 1);
        await demo.CreateGroupAsync("pricing", "orders");

        n.Step("Create shadow \"pricing-v2\" of the live group \"pricing\" (CreateShadow)");
        var created = await demo.OkAsync<ShadowCommands, ShadowCreated, ShadowError>(c => c.HandleAsync(new CreateShadow("pricing", "pricing-v2")), "ops:carol");
        n.Data($"shadow {created.Name} ({ReplayDemo.Short(created.ShadowGroupId)}) of {created.LiveGroup} ({ReplayDemo.Short(created.LiveGroupId)}): same subscriptions, its own offsets");
        n.Data($"results: {created.LiveResultTopic}  and  {created.ShadowResultTopic}");
        var live = await demo.JoinAsync("pricing");
        var shadow = await demo.JoinAsync("pricing-v2");

        n.Step($"{N(Keys * PerKey)} orders are published; both groups process them");
        var orders = (await demo.Broker.GetTopicAsync("orders"))!;
        for (var seq = 0; seq < PerKey; seq++)
            await orders.PublishAsync([.. Enumerable.Range(0, Keys).Select(k => DemoMessages.Message(k, seq))]);
        var production = new Dictionary<string, string>();
        var (liveProcessed, _, _) = await HandleAsync(live, production, V1, guardPublish: true);
        var writesByLive = production.Count;
        _clock.Advance(TimeSpan.FromMilliseconds(25));
        var (shadowProcessed, flagged, refused) = await HandleAsync(shadow, production, V2, guardPublish: false);
        var shipped = shipments.Handles.Single().Log!.LogEndOffset;
        var writesByShadow = production.Count - writesByLive;
        n.Data($"pricing     processed {liveProcessed}, wrote {writesByLive} order rows, published {shipped} shipments");
        n.Data($"pricing-v2  processed {shadowProcessed}, every delivery flagged IsShadow: {flagged == shadowProcessed}, wrote {writesByShadow} order rows");
        if (writesByShadow == 0 && flagged == shadowProcessed)
            n.Good("The shadow's handler saw IsShadow on every delivery and wrote no production data.");
        else
            n.Bad($"The shadow wrote {writesByShadow} rows.");

        n.Step("Isolation: the shadow's publish and its command against the live group are refused");
        var publishRefused = refused?.Code == ConsumerErrorCode.ShadowRefused;
        n.Data($"pricing-v2 publish to \"shipments\" (the check v2 forgot): {refused?.Code.ToString() ?? "allowed"}");
        var command = await shadow.SendAsync(new RewindGroup("pricing", new SubscriptionTarget.Topic("orders"), new RewindTo.Earliest()), c =>
            ReplayDemo.RewindAsync(demo, "pricing", "orders", new RewindTo.Earliest(), "pricing-v2"));
        var commandRefused = command.IsFailure && command.Error.Code == ConsumerErrorCode.ShadowRefused;
        n.Data($"pricing-v2 RewindGroup(\"pricing\"): {(commandRefused ? command.Error.Code.ToString() : "allowed")}");
        var shipmentsFromShadow = shipments.Handles.Single().Log!.LogEndOffset - shipped;
        if (publishRefused && commandRefused && shipmentsFromShadow == 0)
            n.Good($"Nothing from the shadow reached \"shipments\" ({N(shipped)} records, all from pricing) or the live group.");
        else
            n.Bad($"{shipmentsFromShadow} shipments from the shadow.");

        n.Step("Compare the results by source position (CompareShadow)");
        var compared = await demo.OkAsync<ShadowCommands, ShadowCompared, ShadowError>(c => c.HandleAsync(new CompareShadow("pricing-v2")), "ops:carol");
        var report = compared.Report;
        n.Data($"matches {report.Matches}   mismatches {report.Mismatches.Count}   missing {report.Missing.Count}   extra {report.Extra.Count}   duplicates {report.Duplicates}");
        n.Data($"shadow latency: median {report.Latency.MedianMs} ms, p95 {report.Latency.P95Ms} ms over {report.Latency.Count} results");
        var mismatch = report.Mismatches.FirstOrDefault();
        string? liveValue = null, shadowValue = null;
        if (mismatch is not null)
        {
            liveValue = Encoding.UTF8.GetString(mismatch.Live.Value!);
            shadowValue = Encoding.UTF8.GetString(mismatch.Shadow.Value!);
            n.Alert("MISMATCH", $"{ReplayDemo.Short(mismatch.Source.PartitionId)}@{mismatch.Source.Offset} ({Encoding.UTF8.GetString(mismatch.Live.Key!)}):  live {liveValue}   shadow {shadowValue}");
        }

        if (report.Matches == Keys * PerKey - 1 && report.Mismatches.Count == 1 && report.Missing.Count == 0 && report.Extra.Count == 0)
            n.Good($"{n.Bold(N(report.Matches))} of {N(Keys * PerKey)} match; the one mismatch is v2's rounding bug, shown with both values.");
        else
            n.Bad($"{report.Matches} matches, {report.Mismatches.Count} mismatches.");

        n.Step("Promote \"pricing-v2\" (PromoteShadow): the live group drains first");
        for (var k = 0; k < Keys; k++)
            await orders.PublishAsync([DemoMessages.Message(k, PerKey)]);
        var held = GroupDemo.Poll(live);
        await GroupDemo.AckAsync(live, [.. held.Take(12)]);
        var shadowRest = await DrainShadowAsync(shadow);
        n.Data($"pricing holds {held.Count - 12} leased messages; pricing-v2 processed the {shadowRest} new ones on its own offsets");
        var promotion = demo.OkAsync<ShadowCommands, ShadowPromoted, ShadowError>(c => c.HandleAsync(new PromoteShadow("pricing-v2", TimeSpan.FromSeconds(30))), "ops:carol");
        var liveRuntime = demo.Coordinator.Find(created.LiveGroupId)!;
        for (var i = 0; i < 5_000 && !liveRuntime.IsDraining && !promotion.IsCompleted; i++)
            await Task.Delay(2); // the promotion has started its drain
        var waited = liveRuntime.IsDraining && !promotion.IsCompleted;
        n.Say($"Promotion waiting: {(waited ? "draining" : "done")}; pricing gets no new deliveries meanwhile ({GroupDemo.Poll(live).Count} polled).");
        _clock.Advance(TimeSpan.FromSeconds(2));
        await GroupDemo.AckAsync(live, [.. held.Skip(12)]);
        n.Say($"pricing acks its last {held.Count - 12} after 2 s.");
        var promoted = await promotion;
        n.Data($"promoted {promoted.Name} = {ReplayDemo.Short(promoted.GroupId)} (was pricing-v2); retired {ReplayDemo.Short(promoted.RetiredLiveGroupId)}; drained in {promoted.Drained.TotalSeconds:0.0} s, {promoted.LeasesRevoked} leases revoked");
        var oldGone = live.Poll().IsFailure && shadow.Poll().IsFailure;

        n.Step("\"pricing\" is now v2: it continues from v1's offsets and goes live");
        var next = await demo.JoinAsync("pricing");
        var redelivered = await ReplayDemo.DrainAsync(next);
        for (var k = 0; k < 10; k++)
            await orders.PublishAsync([DemoMessages.Message(k, PerKey + 1)]);
        var shippedBefore = shipments.Handles.Single().Log!.LogEndOffset;
        var (processedAfter, flaggedAfter, refusedAfter) = await HandleAsync(next, production, V2, guardPublish: false);
        var shippedAfter = shipments.Handles.Single().Log!.LogEndOffset - shippedBefore;
        n.Data($"redelivered after the switch: {redelivered.Count}; new orders processed: {processedAfter}, flagged IsShadow: {flaggedAfter}; shipments published: {shippedAfter}");
        var promotedIsShadow = promoted.GroupId == created.ShadowGroupId && next.GroupId == created.ShadowGroupId;
        if (promotedIsShadow && oldGone && redelivered.Count == 0 && processedAfter == 10 && shippedAfter == 10 && refusedAfter is null && waited)
            n.Good("v2 has v1's name and offsets: nothing skipped or processed twice, and its publishes now reach production.");
        else
            n.Bad($"promoted {promotedIsShadow}, old gone {oldGone}, redelivered {redelivered.Count}, processed {processedAfter}, shipped {shippedAfter}.");

        next.Leave();
        return new ShadowOutcome(
            liveProcessed, shadowProcessed, flagged, writesByShadow, report.Matches, report.Mismatches.Count, liveValue, shadowValue,
            report.Missing.Count, report.Extra.Count, report.Latency.MedianMs, publishRefused, shipmentsFromShadow, commandRefused, waited, promoted.LeasesRevoked,
            promotedIsShadow, oldGone, redelivered.Count, processedAfter, shippedAfter);
    }

    private static async Task<int> DrainShadowAsync(GroupMember shadow)
    {
        var count = 0;
        foreach (var batch in Enumerable.Range(0, 100).Select(_ => GroupDemo.Poll(shadow)).TakeWhile(b => b.Count > 0))
        {
            foreach (var d in batch)
                await shadow.EmitResultAsync(d, d.Message.Key, Encoding.UTF8.GetBytes(V2(d)));
            await GroupDemo.AckAsync(shadow, batch);
            count += batch.Count;
        }

        return count;
    }

    /// <summary>
    /// The handler: records the order row unless the delivery is a shadow's, records its result, and publishes a shipment
    /// (guarded by IsShadow when <paramref name="guardPublish"/>, as v1 does; v2 forgot). Returns the count, the shadow-flagged
    /// count, and the first refused publish.
    /// </summary>
    private static async Task<(int Processed, int Flagged, ConsumerError? Refused)> HandleAsync(
        GroupMember member, Dictionary<string, string> production, Func<GroupDelivery, string> handler, bool guardPublish)
    {
        var processed = 0;
        var flagged = 0;
        ConsumerError? refused = null;
        for (var round = 0; round < 100; round++)
        {
            var batch = GroupDemo.Poll(member);
            if (batch.Count == 0)
                break;
            foreach (var delivery in batch)
            {
                var result = handler(delivery);
                if (delivery.IsShadow)
                    flagged++;
                else
                    production[Text(delivery)] = result;
                var emitted = await member.EmitResultAsync(delivery, delivery.Message.Key, Encoding.UTF8.GetBytes(result));
                if (emitted.IsFailure)
                    throw new InvalidOperationException(emitted.Error.Message);
                if (!guardPublish || !delivery.IsShadow)
                {
                    var published = await member.PublishAsync("shipments", [new AppendRecord(delivery.Message.Key, Encoding.UTF8.GetBytes(result))]);
                    if (published.IsFailure)
                        refused ??= published.Error;
                }

                processed++;
            }

            await GroupDemo.AckAsync(member, batch);
        }

        return (processed, flagged, refused);
    }
}

/// <summary>
/// The audit trail: a rewind that supersedes a dead letter (ops:alice), a group subscribed at a time (ops:bob), a shadow
/// created, compared and promoted (ops:carol). Every action is in messaging_group_actions with its actor and time, with its
/// details in subtype tables; the superseded dead letter is in the dead-letter audit too.
/// </summary>
internal sealed class ReplayAuditScenario(Narrator narrator, string directory)
{
    private readonly DemoClock _clock = new(GroupDemo.ClockStart);

    public async Task<ReplayAuditOutcome> RunAsync()
    {
        var n = narrator;
        n.Title("Replay: every rewind, start position, shadow and promotion is audited with its actor");
        await using var demo = await DemoBroker.StartAsync(directory, _clock, new SeededJitter(DeadLetterDemo.Seed));
        await demo.CreateTopicAsync("orders", 1);
        await demo.CreateGroupAsync("pickers", "orders");
        await demo.GroupOkAsync(c => c.HandleAsync(new SetRetryPolicy("pickers", new SubscriptionTarget.Topic("orders"), RetryPolicy.Default with { MaxAttempts = 1 })));
        var orders = (await demo.Broker.GetTopicAsync("orders"))!;
        await orders.PublishAsync([.. Enumerable.Range(0, 10).Select(k => DemoMessages.Message(k, 0))]);
        var names = new Dictionary<Guid, string>();

        n.Step("\"pickers\" processes 10 orders; key-0003's cannot be parsed and is dead-lettered");
        var member = await demo.JoinAsync("pickers");
        names[member.GroupId] = "pickers (v1)";
        foreach (var delivery in GroupDemo.Poll(member))
        {
            if (ReplayDemo.KeyOf(delivery) == "key-0003")
                await member.NackAsync(delivery, reason: DeadLetterDemo.ParseError);
            else
                await GroupDemo.AckAsync(member, [delivery]);
        }

        Tick();
        n.Step("ops:alice rewinds \"pickers\" to earliest: the dead letter is superseded, not processed twice");
        await ReplayDemo.RewindAsync(demo, "pickers", "orders", new RewindTo.Earliest(), "ops:alice");
        var again = await ReplayDemo.DrainAsync(member);
        n.Say($"{again.Count} orders processed again, key-0003's from the log; its dead letter is resolved as superseded.");
        member.Leave();

        Tick();
        n.Step("ops:bob creates \"reports\", subscribed from 09:00:00");
        var reports = await demo.OkAsync<GroupCommands, GroupDefinition, GroupError>(c => c.HandleAsync(new CreateGroup("reports")), "ops:bob");
        names[reports.Id] = "reports";
        await demo.OkAsync<GroupCommands, GroupSubscriptionInfo, GroupError>(
            c => c.HandleAsync(new Subscribe("reports", new SubscriptionTarget.Topic("orders"), new RewindTo.Time(GroupDemo.ClockStart))), "ops:bob");

        Tick();
        n.Step("ops:carol creates shadow \"pickers-v2\", compares it, and promotes it");
        var created = await demo.OkAsync<ShadowCommands, ShadowCreated, ShadowError>(c => c.HandleAsync(new CreateShadow("pickers", "pickers-v2")), "ops:carol");
        names[created.ShadowGroupId] = "pickers-v2 -> pickers";
        Tick();
        await demo.OkAsync<ShadowCommands, ShadowCompared, ShadowError>(c => c.HandleAsync(new CompareShadow("pickers-v2", ["host"])), "ops:carol");
        Tick();
        await demo.OkAsync<ShadowCommands, ShadowPromoted, ShadowError>(c => c.HandleAsync(new PromoteShadow("pickers-v2", TimeSpan.Zero)), "ops:carol");

        n.Step("The audit trail (messaging_group_actions and its subtype tables)");
        var (actions, details) = await demo.QueryAsync(async db =>
        {
            var rows = (await db.GroupActions.ToListAsync()).OrderBy(a => a.At).ThenBy(a => a.Id).ToList();
            var text = new Dictionary<Guid, string>();
            foreach (var r in await db.RewindPartitions.ToListAsync())
                text[r.ActionId] = $"{ReplayDemo.Short(r.PartitionId)}: {r.FromCommitted} -> {r.ToOffset}, {r.ParksCleared} park cleared";
            foreach (var s in await db.DeadLetterSupersedes.ToListAsync())
                text[s.RewindActionId] += ", 1 letter superseded";
            foreach (var s in await db.StartPositions.ToListAsync())
                text[s.ActionId] = s.PositionCode;
            foreach (var s in await db.StartPositionTimes.ToListAsync())
                text[s.ActionId] += " " + ReplayDemo.Clock(new DateTimeOffset(s.AtUtc, TimeSpan.Zero));
            foreach (var s in await db.ShadowCreations.ToListAsync())
                text[s.ActionId] = $"shadow {ReplayDemo.Short(s.ShadowGroupId)} of {ReplayDemo.Short(s.LiveGroupId)}";
            foreach (var c in await db.ShadowComparisons.ToListAsync())
                text[c.ActionId] = $"{c.Matches} match, {c.Mismatches} mismatch, {c.Missing} missing, {c.Extra} extra";
            foreach (var h in await db.ShadowComparisonIgnoredHeaders.ToListAsync())
                text[h.ActionId] += $"; ignore {h.HeaderName}";
            foreach (var p in await db.Promotions.ToListAsync())
                text[p.ActionId] = $"retired {ReplayDemo.Short(p.RetiredLiveGroupId)}, {p.LeasesRevoked} leases revoked";
            return (rows, text);
        });
        n.DataHeader("time      actor       action           group                  details");
        foreach (var a in actions)
        {
            var group = names.TryGetValue(a.GroupId, out var name) ? name : ReplayDemo.Short(a.GroupId);
            n.Data($"{ReplayDemo.Clock(new DateTimeOffset(a.At, TimeSpan.Zero))}  {a.Actor,-10}  {a.ActionCode,-15}  {group,-21}  {details.GetValueOrDefault(a.Id, "")}");
        }

        var letters = await demo.QueryAsync(async db => (await db.DeadLetterActions.ToListAsync()).OrderBy(a => a.At).ThenBy(a => a.Id).ToList());
        n.DataHeader("dead-letter audit (messaging_dead_letter_actions)");
        foreach (var l in letters)
            n.Data($"{ReplayDemo.Clock(new DateTimeOffset(l.At, TimeSpan.Zero))}  {l.Actor,-10}  {l.ActionCode}");

        var counts = await demo.QueryAsync(async db => (await db.RewindPartitions.CountAsync(), await db.DeadLetterSupersedes.CountAsync(), await db.Promotions.CountAsync()));
        var outcome = new ReplayAuditOutcome(
            [.. actions.Select(a => (a.ActionCode, a.Actor))], [.. letters.Select(l => (l.ActionCode, l.Actor))], counts.Item1, counts.Item2, counts.Item3);
        if (DemoRunner.Succeeded(outcome))
            n.Good("Each action is recorded once, with its actor, its time and its details; the retired group's history is kept.");
        else
            n.Bad($"{outcome.Actions.Count} actions recorded.");
        return outcome;
    }

    private void Tick() => _clock.Advance(TimeSpan.FromMinutes(1));
}
