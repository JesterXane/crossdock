using System.Buffers.Binary;
using System.Globalization;
using System.Text;
using Crossdock.Messaging.Data.Entities;
using Crossdock.Messaging.Groups;
using Crossdock.Messaging.Groups.DeadLetters;
using Crossdock.Messaging.Groups.Offsets;
using Crossdock.Messaging.Groups.Retries;
using Crossdock.Messaging.Storage;
using Microsoft.EntityFrameworkCore;
using static Crossdock.Messaging.Demo.Narrator;

namespace Crossdock.Messaging.Demo.Scenarios;

/// <summary>What the poison scenario found. Times are simulated milliseconds since the member joined.</summary>
internal sealed record PoisonOutcome(
    int HealthyKeys, int PerKey, long HealthyProcessed, long HealthyDoneMs, IReadOnlyList<long> FailedAtMs, IReadOnlyList<long> BackoffMs,
    IReadOnlyList<long> WaitedMs, bool DeadLettered, int Held, long PoisonProcessed);

/// <summary>What the parked scenario found.</summary>
internal sealed record ParkedOutcome(
    string Reason, string? Detail, int Attempts, string Original, long SourceOffset, IReadOnlyList<string> HeaderNames, int Held, long HealthyAfter,
    long PoisonDelivered, long Lag, int HeldInLag);

/// <summary>What the restart scenario found.</summary>
internal sealed record RestartOutcome(
    IReadOnlyList<int> AttemptsBefore, IReadOnlyList<int> AttemptsAfter, bool ParkedAfterRestart, int Letters, long HealthyAfter, long PoisonDelivered);

/// <summary>What the redrive scenario found: each delivery after the redrive, in order.</summary>
internal sealed record RedriveOutcome(IReadOnlyList<string> Delivered, IReadOnlyList<bool> FromDeadLetterQueue, long OutOfOrder, long Duplicated, DeadLetterStatus Status, int AfterwardsDelivered);

/// <summary>What the filters and audit scenario found.</summary>
internal sealed record FiltersOutcome(
    int Letters, IReadOnlyList<string> ByKey, IReadOnlyList<string> ByTime, IReadOnlyList<string> ByReason, IReadOnlyList<string> Redriven,
    IReadOnlyList<string> ProcessedAfterRedrive, IReadOnlyList<string> ReleasedHeld, DeadLetterStatus DiscardedStatus, IReadOnlyList<(string Code, string Actor)> Audit);

/// <summary>The shared jitter generator (Xoshiro256**) from a seed, so a demo run is the same every time.</summary>
internal sealed class SeededJitter(ulong seed) : Crossdock.Resilience.IJitterSource
{
    private readonly Crossdock.Resilience.Xoshiro256StarStar _random = Crossdock.Resilience.Xoshiro256StarStar.FromSeed(seed);

    public ulong InRange(ulong low, ulong high)
    {
        lock (_random)
            return _random.InRange(low, high);
    }
}

/// <summary>Shared pieces of the MSG 5 scenarios.</summary>
internal static class DeadLetterDemo
{
    public const string Topic = "orders";
    public const string Group = "pickers";
    public const string ParseError = "cannot parse SKU";
    public const string TimeoutError = "warehouse timeout";
    public const int Seed = 160;
    public const long TickMs = 100;

    public static Task<DemoBroker> StartAsync(string directory, DemoClock clock) => DemoBroker.StartAsync(directory, clock, new SeededJitter(Seed));

    /// <summary>Publishes <paramref name="perKey"/> messages for keys 0 to <paramref name="keys"/> - 1, in rounds.</summary>
    public static async Task PublishAsync(DemoBroker demo, int keys, int perKey, int firstSequence = 0, int firstKey = 0)
    {
        var topic = (await demo.Broker.GetTopicAsync(Topic))!;
        for (var seq = firstSequence; seq < firstSequence + perKey; seq++)
            await topic.PublishAsync([.. Enumerable.Range(firstKey, keys).Select(k => DemoMessages.Message(k, seq))]);
    }

    public static bool IsKey(GroupDelivery delivery, int key) => delivery.Message.Key is { } k && Encoding.UTF8.GetString(k) == DemoMessages.Key(key);

    public static string Text(GroupDelivery delivery) => Encoding.UTF8.GetString(delivery.Message.Value!);

    /// <summary>One poll: the poisoned messages are nacked with their reason, every other one acked. Returns both.</summary>
    public static async Task<(List<GroupDelivery> Processed, List<GroupDelivery> Failed)> TickAsync(
        GroupMember member, Func<GroupDelivery, bool> poisoned, Func<GroupDelivery, string>? reason = null)
    {
        var processed = new List<GroupDelivery>();
        var failed = new List<GroupDelivery>();
        foreach (var delivery in GroupDemo.Poll(member))
        {
            if (poisoned(delivery))
            {
                failed.Add(delivery);
                var nacked = await member.NackAsync(delivery, reason: reason?.Invoke(delivery) ?? ParseError);
                if (nacked.IsFailure)
                    throw new InvalidOperationException(nacked.Error.Message);
            }
            else
            {
                processed.Add(delivery);
            }
        }

        await GroupDemo.AckAsync(member, processed);
        return (processed, failed);
    }

    /// <summary>Consumes tick by tick until the group has a dead-lettered park (or a minute passes); returns what was processed.</summary>
    public static async Task<List<GroupDelivery>> UntilParkedAsync(DemoClock clock, GroupRuntime runtime, GroupMember member, Func<GroupDelivery, bool> poisoned, Func<GroupDelivery, string>? reason = null)
    {
        var processed = new List<GroupDelivery>();
        var parkedBefore = runtime.Parked.Count(p => p.State == ParkState.DeadLettered);
        for (var t = 0L; t < 60_000 && runtime.Parked.Count(p => p.State == ParkState.DeadLettered) == parkedBefore; t += TickMs)
        {
            processed.AddRange((await TickAsync(member, poisoned, reason)).Processed);
            clock.Advance(TimeSpan.FromMilliseconds(TickMs));
        }

        return processed;
    }

    public static string Ms(long ms) => GroupDemo.Seconds(ms);

    public static string At(DemoClock clock, DateTimeOffset at) => "+" + ((at - clock.Start).TotalSeconds).ToString("0.0", CultureInfo.InvariantCulture) + " s";

    public static string Short(Guid id) => id.ToString("N")[^8..];

    public static string KeyOf(DeadLetter letter) => letter.Original.Key is { } key ? Encoding.UTF8.GetString(key) : "(no key)";

    /// <summary>A reserved header's value, decoded for display.</summary>
    public static string Show(RecordHeader header) => header.Key switch
    {
        DeadLetterFormat.Version => header.Value![0].ToString(CultureInfo.InvariantCulture),
        DeadLetterFormat.Attempts => BinaryPrimitives.ReadInt32BigEndian(header.Value).ToString(CultureInfo.InvariantCulture),
        DeadLetterFormat.SourceOffset or DeadLetterFormat.SourceTimestamp => BinaryPrimitives.ReadInt64BigEndian(header.Value).ToString(CultureInfo.InvariantCulture),
        DeadLetterFormat.Id or DeadLetterFormat.Group or DeadLetterFormat.SourceTopic or DeadLetterFormat.SourcePartition or DeadLetterFormat.Redrive =>
            new Guid(header.Value, bigEndian: true).ToString(),
        _ => header.Value is null ? "(null)" : Encoding.UTF8.GetString(header.Value),
    };
}

/// <summary>
/// Poison isolation: one partition holds 101 keys, 5 messages each. key-0000's first message can never be processed (the
/// handler cannot parse it). The group retries it with backoff (1, 2, 4, 8 s, full jitter: a random wait from 0 to each)
/// while the other 100 keys finish, and after 5 attempts it is given up on: dead-lettered, with key-0000 parked.
/// </summary>
internal sealed class PoisonScenario(Narrator narrator, string directory)
{
    private readonly DemoClock _clock = new(GroupDemo.ClockStart);

    public int HealthyKeys { get; init; } = 100;

    public int PerKey { get; init; } = 5;

    public int MillisecondsPerTick { get; init; } = 25;

    public async Task<PoisonOutcome> RunAsync()
    {
        var n = narrator;
        n.Title("Dead letters: a poisoned key retries with backoff while 100 keys finish");
        await using var demo = await DeadLetterDemo.StartAsync(directory, _clock);

        n.Step($"One partition, {HealthyKeys + 1} keys, {PerKey} messages each");
        await demo.CreateTopicAsync(DeadLetterDemo.Topic, 1);
        await demo.CreateGroupAsync(DeadLetterDemo.Group, DeadLetterDemo.Topic);
        await DeadLetterDemo.PublishAsync(demo, HealthyKeys + 1, PerKey);
        var policy = RetryPolicy.Default;
        n.Say($"{n.Bold(DemoMessages.Key(0))}'s first message is poison: the handler fails it every time (\"{DeadLetterDemo.ParseError}\").");
        n.Say($"Retry policy: {policy.MaxAttempts} attempts, backoff {DeadLetterDemo.Ms(policy.InitialBackoffMs)} doubling (cap {DeadLetterDemo.Ms(policy.MaxBackoffMs)}), full jitter: a random wait, 0 to the backoff.");

        n.Step("Group \"pickers\" consumes; the poisoned message is retried at the head of its key");
        var member = await demo.JoinAsync(DeadLetterDemo.Group);
        var runtime = demo.Coordinator.Running.Single();
        var failedAt = new List<long>();
        var waited = new List<long>();
        long healthy = 0;
        long poisonProcessed = 0;
        long? healthyDone = null;
        var healthyTotal = (long)HealthyKeys * PerKey;
        long now = 0;
        var parked = false;
        while (!parked && now < 60_000)
        {
            var (processed, failed) = await DeadLetterDemo.TickAsync(member, d => DeadLetterDemo.IsKey(d, 0) && DeadLetterDemo.Text(d).EndsWith(":0", StringComparison.Ordinal));
            healthy += processed.Count(d => !DeadLetterDemo.IsKey(d, 0));
            poisonProcessed += processed.Count(d => DeadLetterDemo.IsKey(d, 0));
            foreach (var _ in failed)
            {
                if (failedAt.Count > 0)
                    waited.Add(now - failedAt[^1]);
                failedAt.Add(now);
            }

            if (healthyDone is null && healthy == healthyTotal)
                healthyDone = now;
            parked = runtime.Parked.Any(p => p.State == ParkState.DeadLettered);
            n.Panel(View(n, now, healthy, healthyTotal, healthyDone, failedAt, waited, parked));
            n.Pause(MillisecondsPerTick);
            _clock.Advance(TimeSpan.FromMilliseconds(DeadLetterDemo.TickMs));
            now += DeadLetterDemo.TickMs;
        }

        n.EndPanel();
        var backoffs = Enumerable.Range(1, Math.Max(0, failedAt.Count - 1)).Select(policy.BackoffMs).ToList();
        if (healthyDone is { } done && done < 1_000)
            n.Good($"The {HealthyKeys} healthy keys finished at {n.Bold(DeadLetterDemo.Ms(done))}: {N(healthy)} messages, none waiting on the poisoned key.");
        else
            n.Bad($"The healthy keys finished at {DeadLetterDemo.Ms(healthyDone ?? -1)}.");
        var waits = string.Join(", ", waited.Select(DeadLetterDemo.Ms));
        if (waited.Count == backoffs.Count && waited.Zip(backoffs).All(w => w.First <= w.Second + DeadLetterDemo.TickMs))
            n.Good($"{DemoMessages.Key(0)}:0 was retried after {waits}: each within its backoff of {string.Join(", ", backoffs.Select(DeadLetterDemo.Ms))}.");
        else
            n.Bad($"Retries after {waits}; backoffs {string.Join(", ", backoffs.Select(DeadLetterDemo.Ms))}.");
        var park = runtime.Parked.FirstOrDefault();
        if (parked && park is not null)
            n.Good($"After attempt {failedAt.Count} it is in the dead-letter queue and {DemoMessages.Key(0)} is parked: its {park.HeldInPartition} later messages wait, in order.");
        else
            n.Bad("It was not dead-lettered.");
        member.Leave();
        return new PoisonOutcome(HealthyKeys, PerKey, healthy, healthyDone ?? -1, failedAt, backoffs, waited, parked, park?.HeldInPartition ?? 0, poisonProcessed);
    }

    private static List<string> View(Narrator n, long now, long healthy, long total, long? done, List<long> failedAt, List<long> waited, bool parked)
    {
        var lines = new List<string>
        {
            $"clock {n.Bold(DeadLetterDemo.Ms(now).PadLeft(6))}",
            $"100 healthy keys   {GroupDemo.Bar(n, healthy, total, 40)}  {N(healthy),3} / {N(total)}" + (done is { } d ? n.Green($"   done at {DeadLetterDemo.Ms(d)}") : ""),
            $"{DemoMessages.Key(0)}:0         " + (parked ? n.Red("DEAD-LETTERED, key parked") : n.Yellow($"failed {failedAt.Count} of {RetryPolicy.Default.MaxAttempts} attempts")),
        };
        for (var i = 0; i < failedAt.Count; i++)
        {
            var retry = i < waited.Count
                ? $"retried after {DeadLetterDemo.Ms(waited[i])} (backoff {DeadLetterDemo.Ms(RetryPolicy.Default.BackoffMs(i + 1))}, wait 0 to {DeadLetterDemo.Ms(RetryPolicy.Default.BackoffMs(i + 1))})"
                : i + 1 == RetryPolicy.Default.MaxAttempts ? "no attempts left: to the dead-letter queue" : "waiting...";
            lines.Add(n.Dim($"  attempt {i + 1} failed at {DeadLetterDemo.Ms(failedAt[i]),6}  ") + retry);
        }

        return lines;
    }
}

/// <summary>
/// Parked: after its 5th attempt the poisoned message is a record of the hidden dead-letter queue topic
/// <c>__dlq.pickers.orders</c>, with its reason and attempt count in reserved headers. Its key is parked: new messages of the
/// key are held while every other key keeps flowing, and the held ones count as lag but not as lag growth.
/// </summary>
internal sealed class ParkedScenario(Narrator narrator, string directory)
{
    private readonly DemoClock _clock = new(GroupDemo.ClockStart);

    public async Task<ParkedOutcome> RunAsync()
    {
        var n = narrator;
        n.Title("Dead letters: the poisoned message is in the dead-letter queue, its key parked");
        await using var demo = await DeadLetterDemo.StartAsync(directory, _clock);
        await demo.CreateTopicAsync(DeadLetterDemo.Topic, 1);
        await demo.CreateGroupAsync(DeadLetterDemo.Group, DeadLetterDemo.Topic);
        await DeadLetterDemo.PublishAsync(demo, 101, 5);
        var member = await demo.JoinAsync(DeadLetterDemo.Group);
        var runtime = demo.Coordinator.Running.Single();

        n.Step("key-0000's first message fails 5 attempts");
        await DeadLetterDemo.UntilParkedAsync(_clock, runtime, member, d => DeadLetterDemo.IsKey(d, 0) && DeadLetterDemo.Text(d).EndsWith(":0", StringComparison.Ordinal));
        n.Say("Given up on after its 5th attempt, while the 100 other keys were processed.");

        n.Step("The dead letter, as the list command shows it");
        var letter = (await demo.DeadLettersOkAsync(c => c.HandleAsync(new ListDeadLetters(DeadLetterDemo.Group, DeadLetterTarget.Topic(DeadLetterDemo.Topic))))).Single();
        var queues = await demo.DeadLettersOkAsync(c => c.HandleAsync(new ListDeadLetterQueues(DeadLetterDemo.Group)));
        n.Data($"queue          {n.Bold(queues.Single().DlqTopic)}  (hidden topic: 1 partition, kept forever, fsync before ack)");
        n.Data($"letter         {letter.Id}  at DLQ offset {letter.DlqOffset}");
        n.Data($"original       key {DeadLetterDemo.KeyOf(letter)}, value \"{Encoding.UTF8.GetString(letter.Original.Value!)}\", from offset {letter.SourceOffset}");
        n.Data($"reason         {n.Yellow(DeadLetterFormat.Code(letter.Reason))}: \"{letter.Detail}\"");
        n.Data($"attempts       {n.Yellow(letter.Attempts.ToString(CultureInfo.InvariantCulture))}");
        n.Data($"dead-lettered  {DeadLetterDemo.At(_clock, letter.DeadLetteredAt)}    status {letter.Status}, key parked on it: {(letter.KeyParkedOnIt ? "yes" : "no")}");
        n.Pause(1500);

        n.Step("The record in the dead-letter queue: the original, then the reserved headers");
        var dlq = (await demo.Broker.GetTopicAsync(queues.Single().DlqTopic))!;
        var record = dlq.Handles.Single().Log!.Read(letter.DlqOffset, 1 << 20).Value.Records.First();
        n.Data($"key {Encoding.UTF8.GetString(record.Key!)}   value \"{Encoding.UTF8.GetString(record.Value!)}\"   timestamp = the dead-letter time");
        foreach (var header in record.Headers)
            n.Data($"{n.Cyan(header.Key.PadRight(24))} {DeadLetterDemo.Show(header)}");
        n.Pause(1500);

        n.Step($"{DemoMessages.Key(0)} is parked; new messages arrive for every key");
        await DeadLetterDemo.PublishAsync(demo, 101, 1, firstSequence: 5);
        long healthy = 0;
        long poison = 0;
        for (var i = 0; i < 10; i++)
        {
            var (processed, _) = await DeadLetterDemo.TickAsync(member, _ => false);
            healthy += processed.Count(d => !DeadLetterDemo.IsKey(d, 0));
            poison += processed.Count(d => DeadLetterDemo.IsKey(d, 0));
            _clock.Advance(TimeSpan.FromMilliseconds(DeadLetterDemo.TickMs));
        }

        var park = runtime.Parked.Single();
        var partition = (await demo.Broker.GetTopicAsync(DeadLetterDemo.Topic))!.Handles.Single();
        var lag = demo.Coordinator.Lag(runtime.Id, partition);
        var held = demo.Coordinator.HeldIn(runtime.Id, partition.Id);
        if (healthy == 100 && poison == 0)
            n.Good($"The 100 other keys processed their new message; {DemoMessages.Key(0)}'s {park.HeldInPartition} messages are held, in the log, unacked.");
        else
            n.Bad($"{healthy} healthy and {poison} {DemoMessages.Key(0)} messages processed.");
        n.Good($"Lag {N(lag)} = {N(held)} held: the lag signal of the auto-scaler counts {N(lag - held)} (splitting cannot help a parked key).");
        member.Leave();
        return new ParkedOutcome(
            DeadLetterFormat.Code(letter.Reason), letter.Detail, letter.Attempts, Encoding.UTF8.GetString(letter.Original.Value!), letter.SourceOffset,
            [.. record.Headers.Select(h => h.Key)], park.HeldInPartition, healthy, poison, lag, held);
    }
}

/// <summary>
/// Restarts: the broker stops after two failed attempts and starts again on the same files; the next delivery is attempt 3.
/// After the message is dead-lettered, a second restart keeps the park: the key's new messages are still held.
/// </summary>
internal sealed class RestartScenario(Narrator narrator, string directory)
{
    private readonly DemoClock _clock = new(GroupDemo.ClockStart);

    public async Task<RestartOutcome> RunAsync()
    {
        var n = narrator;
        n.Title("Dead letters: a restart keeps the failed attempts and the parked key");
        var poisoned = (GroupDelivery d) => DeadLetterDemo.IsKey(d, 0) && DeadLetterDemo.Text(d).EndsWith(":0", StringComparison.Ordinal);
        var before = new List<int>();
        await using (var demo = await DeadLetterDemo.StartAsync(directory, _clock))
        {
            await demo.CreateTopicAsync(DeadLetterDemo.Topic, 1);
            await demo.CreateGroupAsync(DeadLetterDemo.Group, DeadLetterDemo.Topic);
            await DeadLetterDemo.PublishAsync(demo, 2, 3);
            var member = await demo.JoinAsync(DeadLetterDemo.Group);
            n.Step($"{DemoMessages.Key(0)}:0 fails twice, then the broker stops");
            for (var t = 0; t < 40 && before.Count < 2; t++)
            {
                before.AddRange((await DeadLetterDemo.TickAsync(member, poisoned)).Failed.Select(d => d.Attempt));
                _clock.Advance(TimeSpan.FromMilliseconds(DeadLetterDemo.TickMs));
            }

            n.Say($"Failed attempts: {string.Join(", ", before)}. Saved in __consumer_offsets with each failure (offsets record v2).");
        }

        n.Note("broker stopped; started again on the same files");
        var after = new List<int>();
        await using (var demo = await DeadLetterDemo.StartAsync(directory, _clock))
        {
            var member = await demo.JoinAsync(DeadLetterDemo.Group);
            var runtime = demo.Coordinator.Running.Single();
            n.Step("The member polls again");
            for (var t = 0; t < 600 && !runtime.Parked.Any(p => p.State == ParkState.DeadLettered); t++)
            {
                var failed = (await DeadLetterDemo.TickAsync(member, poisoned)).Failed;
                foreach (var delivery in failed)
                {
                    after.Add(delivery.Attempt);
                    n.Data($"{DeadLetterDemo.At(_clock, _clock.GetUtcNow())}  {DeadLetterDemo.Text(delivery)} delivered as attempt {n.Bold(delivery.Attempt.ToString(CultureInfo.InvariantCulture))}: failed");
                }

                _clock.Advance(TimeSpan.FromMilliseconds(DeadLetterDemo.TickMs));
            }

            if (after.FirstOrDefault() == before.Count + 1)
                n.Good($"The attempt count survived the restart: the next delivery was attempt {after[0]}, and attempt {after[^1]} was the last.");
            else
                n.Bad($"After the restart the attempts were {string.Join(", ", after)}.");
        }

        n.Note("broker stopped again; started again on the same files");
        await using (var demo = await DeadLetterDemo.StartAsync(directory, _clock))
        {
            n.Step("New messages for both keys after the second restart");
            var member = await demo.JoinAsync(DeadLetterDemo.Group);
            var runtime = demo.Coordinator.Running.Single();
            await DeadLetterDemo.PublishAsync(demo, 2, 1, firstSequence: 3);
            var delivered = new List<GroupDelivery>();
            for (var t = 0; t < 10; t++)
            {
                delivered.AddRange((await DeadLetterDemo.TickAsync(member, _ => false)).Processed);
                _clock.Advance(TimeSpan.FromMilliseconds(DeadLetterDemo.TickMs));
            }

            foreach (var delivery in delivered)
                n.Data($"delivered {DeadLetterDemo.Text(delivery)}");
            var park = runtime.Parked.SingleOrDefault();
            var letters = await demo.DeadLettersOkAsync(c => c.HandleAsync(new ListDeadLetters(DeadLetterDemo.Group, DeadLetterTarget.Topic(DeadLetterDemo.Topic))));
            var poison = delivered.Count(d => DeadLetterDemo.IsKey(d, 0));
            if (park is { State: ParkState.DeadLettered } && poison == 0)
                n.Good($"{DemoMessages.Key(0)} is still parked after the restart: its {park.HeldInPartition} messages are held; {DemoMessages.Key(1)} flows.");
            else
                n.Bad($"{DemoMessages.Key(0)} is not parked after the restart.");
            if (letters.Count == 1)
                n.Good("One dead letter, not two: the restart did not write it again.");
            else
                n.Bad($"{letters.Count} dead letters.");
            member.Leave();
            return new RestartOutcome(before, after, park is { State: ParkState.DeadLettered }, letters.Count, delivered.Count(d => !DeadLetterDemo.IsKey(d, 0)), poison);
        }
    }
}

/// <summary>
/// Redrive after the fix: the handler is fixed and the operator redrives key-0000's letter. The group (only this group)
/// delivers the letter, then the key's held messages, in their original order, once each.
/// </summary>
internal sealed class RedriveScenario(Narrator narrator, string directory)
{
    private readonly DemoClock _clock = new(GroupDemo.ClockStart);

    public async Task<RedriveOutcome> RunAsync()
    {
        var n = narrator;
        n.Title("Dead letters: redrive after the fix, in the original order, once each");
        await using var demo = await DeadLetterDemo.StartAsync(directory, _clock);
        await demo.CreateTopicAsync(DeadLetterDemo.Topic, 1);
        await demo.CreateGroupAsync(DeadLetterDemo.Group, DeadLetterDemo.Topic);
        await DeadLetterDemo.PublishAsync(demo, 11, 5);
        var member = await demo.JoinAsync(DeadLetterDemo.Group);
        var runtime = demo.Coordinator.Running.Single();

        n.Step($"{DemoMessages.Key(0)}:0 is dead-lettered; {DemoMessages.Key(0)}:1 to :4 are held");
        await DeadLetterDemo.UntilParkedAsync(_clock, runtime, member, d => DeadLetterDemo.IsKey(d, 0) && DeadLetterDemo.Text(d).EndsWith(":0", StringComparison.Ordinal));
        var letter = (await demo.DeadLettersOkAsync(c => c.HandleAsync(new ListDeadLetters(DeadLetterDemo.Group, DeadLetterTarget.Topic(DeadLetterDemo.Topic))))).Single();
        n.Say($"Letter {DeadLetterDemo.Short(letter.Id)}: {Encoding.UTF8.GetString(letter.Original.Value!)}, {DeadLetterFormat.Code(letter.Reason)} \"{letter.Detail}\", {letter.Attempts} attempts, status {letter.Status}.");
        n.Say($"Held: {runtime.Parked.Single().HeldInPartition} messages of {DemoMessages.Key(0)}. The 10 other keys are done.");

        n.Step("The handler is fixed; the operator redrives the key's letter");
        var redriven = await demo.DeadLettersOkAsync(c => c.HandleAsync(new RedriveDeadLetters(
            DeadLetterDemo.Group, DeadLetterTarget.Topic(DeadLetterDemo.Topic), new DeadLetterFilter { Keys = [Encoding.UTF8.GetBytes(DemoMessages.Key(0))] })));
        n.Say($"RedriveDeadLetters(key {DemoMessages.Key(0)}): {redriven.DeadLetterIds.Count} letter, action {DeadLetterDemo.Short(redriven.ActionId)}. Delivered to group \"{DeadLetterDemo.Group}\" only.");

        n.Step("The group consumes");
        var order = new KeyOrder();
        var delivered = new List<string>();
        var fromDlq = new List<bool>();
        for (var t = 0; t < 20; t++)
        {
            foreach (var delivery in (await DeadLetterDemo.TickAsync(member, _ => false)).Processed)
            {
                order.Add(delivery);
                delivered.Add(DeadLetterDemo.Text(delivery));
                fromDlq.Add(delivery.Redrive is not null);
                var source = delivery.Redrive is { } r
                    ? n.Cyan($"from the dead-letter queue (offset {delivery.Offset}), original offset {r.SourceOffset}")
                    : $"from {DeadLetterDemo.Topic}, offset {delivery.Offset} (held until now)";
                n.Data($"{n.Bold(DeadLetterDemo.Text(delivery))}   attempt {delivery.Attempt}   {source}");
                n.Pause(250);
            }

            _clock.Advance(TimeSpan.FromMilliseconds(DeadLetterDemo.TickMs));
        }

        var status = (await demo.DeadLettersOkAsync(c => c.HandleAsync(new InspectDeadLetter(DeadLetterDemo.Group, DeadLetterTarget.Topic(DeadLetterDemo.Topic), letter.Id)))).Status;
        var again = 0;
        for (var t = 0; t < 10; t++)
        {
            again += (await DeadLetterDemo.TickAsync(member, _ => false)).Processed.Count;
            _clock.Advance(TimeSpan.FromMilliseconds(DeadLetterDemo.TickMs));
        }

        if (order is { OutOfOrder: 0, Duplicated: 0 } && delivered.Count == 5)
            n.Good($"{DemoMessages.Key(0)}:0 to :4 processed in their original order, once each: 0 out of order, 0 duplicates.");
        else
            n.Bad($"{delivered.Count} delivered; {order.OutOfOrder} out of order, {order.Duplicated} duplicates.");
        if (status == DeadLetterStatus.Resolved && again == 0 && runtime.Parked.Count == 0)
            n.Good($"The letter is {status}, the key is no longer parked, and nothing is delivered again.");
        else
            n.Bad($"Letter {status}; {again} delivered again.");
        member.Leave();
        return new RedriveOutcome(delivered, fromDlq, order.OutOfOrder, order.Duplicated, status, again);
    }
}

/// <summary>
/// Filters and audit: six keys are dead-lettered at different times with two reasons. The operator lists letters by key, by
/// time range and by reason, redrives the timeouts, releases one key and discards its letter; every action is in the audit
/// tables with its actor.
/// </summary>
internal sealed class FiltersScenario(Narrator narrator, string directory)
{
    private readonly DemoClock _clock = new(GroupDemo.ClockStart);
    private const string Operator = "demo:operator";
    private const string OnCall = "demo:on-call";

    public async Task<FiltersOutcome> RunAsync()
    {
        var n = narrator;
        n.Title("Dead letters: filters, release, discard and the audit trail");
        await using var demo = await DeadLetterDemo.StartAsync(directory, _clock);
        await demo.CreateTopicAsync(DeadLetterDemo.Topic, 1);
        await demo.CreateGroupAsync(DeadLetterDemo.Group, DeadLetterDemo.Topic);
        var member = await demo.JoinAsync(DeadLetterDemo.Group);
        var runtime = demo.Coordinator.Running.Single();
        var target = DeadLetterTarget.Topic(DeadLetterDemo.Topic);
        string Reason(GroupDelivery d) => DeadLetterDemo.IsKey(d, 1) || DeadLetterDemo.IsKey(d, 4) ? DeadLetterDemo.TimeoutError : DeadLetterDemo.ParseError;

        n.Step("Six keys are dead-lettered, one after another");
        for (var k = 0; k < 6; k++)
        {
            await DeadLetterDemo.PublishAsync(demo, 1, 2, firstKey: k);
            await DeadLetterDemo.UntilParkedAsync(_clock, runtime, member, d => DeadLetterDemo.Text(d).EndsWith(":0", StringComparison.Ordinal), Reason);
            _clock.Advance(TimeSpan.FromSeconds(5));
        }

        var letters = await demo.DeadLettersOkAsync(c => c.HandleAsync(new ListDeadLetters(DeadLetterDemo.Group, target)));
        n.DataHeader("letter    key       reason   detail              attempts  dead-lettered");
        foreach (var l in letters)
            n.Data($"{DeadLetterDemo.Short(l.Id)}  {DeadLetterDemo.KeyOf(l)}  {DeadLetterFormat.Code(l.Reason),-7}  {l.Detail,-18}  {l.Attempts,8}  {DeadLetterDemo.At(_clock, l.DeadLetteredAt)}");
        n.Pause(1500);

        n.Step("List with filters");
        async Task<IReadOnlyList<string>> ListAsync(string label, DeadLetterFilter filter)
        {
            var found = await demo.DeadLettersOkAsync(c => c.HandleAsync(new ListDeadLetters(DeadLetterDemo.Group, target, filter)));
            var keys = found.Select(DeadLetterDemo.KeyOf).ToList();
            n.Data($"{label,-46} {n.Bold(string.Join(", ", keys))}");
            n.Pause(500);
            return keys;
        }

        var byKey = await ListAsync($"key {DemoMessages.Key(2)}", new DeadLetterFilter { Keys = [Encoding.UTF8.GetBytes(DemoMessages.Key(2))] });
        var from = letters[2].DeadLetteredAt;
        var to = letters[4].DeadLetteredAt;
        var byTime = await ListAsync($"dead-lettered {DeadLetterDemo.At(_clock, from)} to before {DeadLetterDemo.At(_clock, to)}", new DeadLetterFilter { DeadLetteredIn = new(from, to) });
        var byReason = await ListAsync("reason contains \"timeout\"", new DeadLetterFilter { Reason = "timeout" });

        n.Step($"The warehouse is back: redrive the timeouts ({Operator})");
        var redriven = await demo.DeadLettersOkAsync(c => c.HandleAsync(new RedriveDeadLetters(DeadLetterDemo.Group, target, new DeadLetterFilter { Reason = "timeout" })), Operator);
        var processed = new List<string>();
        for (var t = 0; t < 10; t++)
        {
            processed.AddRange((await DeadLetterDemo.TickAsync(member, _ => false)).Processed.Select(DeadLetterDemo.Text));
            _clock.Advance(TimeSpan.FromMilliseconds(DeadLetterDemo.TickMs));
        }

        n.Say($"{redriven.DeadLetterIds.Count} letters redriven; processed in order: {string.Join(", ", processed)}.");

        n.Step($"{DemoMessages.Key(3)}'s message is not needed: release the key, then discard its letter ({OnCall})");
        await demo.DeadLettersOkAsync(c => c.HandleAsync(new ReleaseKey(DeadLetterDemo.Group, target, Encoding.UTF8.GetBytes(DemoMessages.Key(3)))), OnCall);
        var released = new List<string>();
        for (var t = 0; t < 5; t++)
        {
            released.AddRange((await DeadLetterDemo.TickAsync(member, _ => false)).Processed.Select(DeadLetterDemo.Text));
            _clock.Advance(TimeSpan.FromMilliseconds(DeadLetterDemo.TickMs));
        }

        n.Say($"Released: {DemoMessages.Key(3)}'s held message {string.Join(", ", released)} was processed; its letter stays open until it is discarded.");
        var letter3 = letters.Single(l => DeadLetterDemo.KeyOf(l) == DemoMessages.Key(3));
        await demo.DeadLettersOkAsync(c => c.HandleAsync(new DiscardDeadLetter(DeadLetterDemo.Group, target, letter3.Id)), OnCall);
        var discarded = (await demo.DeadLettersOkAsync(c => c.HandleAsync(new InspectDeadLetter(DeadLetterDemo.Group, target, letter3.Id)))).Status;
        n.Say($"Letter {DeadLetterDemo.Short(letter3.Id)} is {discarded}.");

        n.Step("The audit trail (messaging_dead_letter_actions and its subtype tables)");
        var audit = await demo.QueryAsync(async db =>
        {
            var actions = await db.DeadLetterActions.AsNoTracking().ToListAsync();
            var keys = await db.DeadLetterRecords.AsNoTracking().Join(db.DeadLetterKeys, r => r.ActionId, k => k.ActionId, (r, k) => new { r.ActionId, r.DeadLetterId, k.Key }).ToListAsync();
            var releases = await db.DeadLetterReleases.AsNoTracking().ToListAsync();
            var discards = await db.DeadLetterDiscards.AsNoTracking().ToListAsync();
            var items = await db.RedriveItems.AsNoTracking().ToListAsync();
            var completions = await db.RedriveCompletions.AsNoTracking().ToListAsync();
            string KeyOfAction(Guid letterAction) => keys.Where(k => k.ActionId == letterAction).Select(k => Encoding.UTF8.GetString(k.Key)).FirstOrDefault() ?? "";
            return actions.OrderBy(a => a.At).ThenBy(a => a.Id).Select(a => (a.ActionCode, a.Actor, a.At, What: a.ActionCode switch
            {
                DeadLetterCodes.DeadLettered => KeyOfAction(a.Id),
                DeadLetterCodes.Redriven => string.Join(", ", items.Where(i => i.RedriveActionId == a.Id).Select(i => KeyOfAction(i.DeadLetterActionId))),
                DeadLetterCodes.RedriveCompleted => KeyOfAction(completions.Single(c => c.ActionId == a.Id).DeadLetterActionId),
                DeadLetterCodes.Released => KeyOfAction(releases.Single(r => r.ActionId == a.Id).DeadLetterActionId),
                DeadLetterCodes.Discarded => KeyOfAction(discards.Single(d => d.ActionId == a.Id).DeadLetterActionId),
                _ => "",
            })).ToList();
        });
        n.DataHeader("at        action             actor           letter of");
        foreach (var row in audit)
            n.Data($"{DeadLetterDemo.At(_clock, new DateTimeOffset(row.At, TimeSpan.Zero)),-8}  {row.ActionCode,-17}  {row.Actor,-14}  {row.What}");
        n.Pause(1500);

        var ok = byKey.SequenceEqual([DemoMessages.Key(2)]) && byTime.SequenceEqual([DemoMessages.Key(2), DemoMessages.Key(3)])
            && byReason.SequenceEqual([DemoMessages.Key(1), DemoMessages.Key(4)]) && discarded == DeadLetterStatus.Resolved;
        if (ok)
            n.Good($"Each filter found its letters; every action is recorded with its actor: {audit.Count} audit rows.");
        else
            n.Bad("A filter or an action did not do what it should.");
        member.Leave();
        return new FiltersOutcome(
            letters.Count, byKey, byTime, byReason, [.. redriven.DeadLetterIds.Select(id => DeadLetterDemo.KeyOf(letters.Single(l => l.Id == id)))], processed, released, discarded,
            [.. audit.Select(a => (a.ActionCode, a.Actor))]);
    }
}
