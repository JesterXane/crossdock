using System.Diagnostics;
using System.Globalization;
using System.Text;
using BenchmarkDotNet.Environments;
using Crossdock.Messaging.Broker;
using Crossdock.Messaging.Exchanges;
using Crossdock.Messaging.Groups;
using Crossdock.Messaging.Groups.Priority;
using Crossdock.Messaging.Scheduling;
using Crossdock.Messaging.Storage;
using Crossdock.Messaging.Topics;
using Microsoft.Extensions.DependencyInjection;

namespace Crossdock.Messaging.Benchmarks;

/// <summary>
/// Delayed, TTL and priority benchmarks (MSG 7), on the module wired as the app wires it, in real time:
/// <list type="bullet">
/// <item>scheduled release: N messages due at the same instant, for a topic and for a queue; how long until all are
/// released, and how late each was (its release timestamp minus its due time);</item>
/// <item>delay-log startup rebuild: the time to rebuild the time index from the delay log against the number waiting;</item>
/// <item>priority serving: a consumer group draining a queue with lanes against the same queue without;</item>
/// <item>TTL check: a consumer group draining a topic whose messages all carry an expiry against one without.</item>
/// </list>
/// The waiting messages are written to the delay log in batches (as the release reads them) and indexed by a restart, so
/// the setup does not pay one fsync per scheduled message.
/// </summary>
internal static class SchedulingBenchmarks
{
    public const string ReportPath = "BenchmarkDotNet.Artifacts/results/Crossdock.Messaging.Benchmarks.SchedulingBenchmarks-report-github.md";

    private const int ReleaseCount = 10_000;
    private const int DrainCount = 100_000;
    private const int Keys = 1_000;

    public static async Task RunAsync()
    {
        var report = new List<string> { "```", "" };
        report.AddRange(HostEnvironmentInfo.GetCurrent().ToFormattedString());
        report.Add("Delayed, TTL and priority messages (MSG 7), real time. The delay log fsyncs before acknowledging; groups ack to");
        report.Add("__consumer_offsets before the ack returns.");
        report.AddRange(["", "```"]);

        await AddAsync(report, ["| Release (all due at once) | Messages | Seconds to release all | Messages/s | Late min ms | Late p50 ms | Late p99 ms | Late max ms |", "| -- | --: | --: | --: | --: | --: | --: | --: |"],
            () => ReleaseRowAsync(TargetKind.Topic),
            () => ReleaseRowAsync(TargetKind.Queue));
        await AddAsync(report, ["| Delay-log rebuild | Waiting messages | Rebuild ms | Microseconds per message |", "| -- | --: | --: | --: |"],
            () => RebuildRowAsync(1_000),
            () => RebuildRowAsync(10_000),
            () => RebuildRowAsync(100_000));
        await AddAsync(report, ["| Group drain | Messages | Seconds | Messages/s |", "| -- | --: | --: | --: |"],
            () => QueueDrainRowAsync(lanes: false),
            () => QueueDrainRowAsync(lanes: true),
            () => TopicDrainRowAsync(ttl: false),
            () => TopicDrainRowAsync(ttl: true));

        Directory.CreateDirectory(Path.GetDirectoryName(ReportPath)!);
        await File.WriteAllLinesAsync(ReportPath, report);
        Console.WriteLine();
        Console.WriteLine($"Report: {Path.GetFullPath(ReportPath)}");
    }

    private static async Task AddAsync(List<string> report, string[] header, params Func<Task<string>>[] rows)
    {
        report.Add("");
        report.AddRange(header);
        foreach (var line in header)
            Console.WriteLine(line);
        foreach (var row in rows)
        {
            var line = await row();
            Console.WriteLine(line);
            report.Add(line);
        }

        Console.WriteLine();
    }

    private static string Key(int k) => "key-" + k.ToString("D4", CultureInfo.InvariantCulture);

    // ---- Release ----

    private static async Task<string> ReleaseRowAsync(TargetKind kind)
    {
        await using var first = await BenchmarkBroker.StartAsync();
        first.KeepFiles = true;
        Guid targetId;
        if (kind == TargetKind.Topic)
        {
            targetId = (await first.CreateTopicAsync("released", 4)).Id;
        }
        else
        {
            await first.ExchangeAsync(c => c.HandleAsync(new DeclareQueue("released", 4, new LogConfig { SegmentBytes = 32 * 1024 * 1024 })));
            targetId = first.Exchanges.FindQueue("released")!.Definition.Id;
        }

        var due = DateTimeOffset.UtcNow.AddSeconds(20).ToUnixTimeMilliseconds();
        ScheduleTarget target = kind == TargetKind.Topic ? new ScheduleTarget.Topic("released") : new ScheduleTarget.Queue("released");
        await WriteWaitingAsync(first, target, kind, targetId, ReleaseCount, due);
        var directory = first.Directory;
        await first.DisposeAsync();

        // The first restart writes the audit rows of the batch-written messages; the second indexes them, and its timer wakes
        // the release at the due time.
        var reconciling = await BenchmarkBroker.StartAsync(directory);
        reconciling.KeepFiles = true;
        await reconciling.DisposeAsync();
        await using var broker = await BenchmarkBroker.StartAsync(directory);
        var scheduler = broker.Services.GetRequiredService<MessageScheduler>();
        if (scheduler.Released > 0 || DateTimeOffset.UtcNow.ToUnixTimeMilliseconds() >= due)
            throw new InvalidOperationException("The broker started after the messages were due; raise the lead time.");
        while (scheduler.Released < ReleaseCount)
            await Task.Delay(1);
        var allReleasedAt = DateTimeOffset.UtcNow.ToUnixTimeMilliseconds();

        var topic = kind == TargetKind.Topic ? (await broker.Broker.GetTopicAsync("released"))! : await broker.Broker.GetTopicAsync(ExchangeNames.ExchangeTopic(""));
        var late = topic!.Layout.Partitions.SelectMany(p => Read(topic.Handle(p.Id)!.Log!))
            .Where(r => DelayFormat.ReleasedFromOf(r.Headers) is not null)
            .Select(r => r.Timestamp - due)
            .Order()
            .ToList();
        if (late.Count != ReleaseCount)
            throw new InvalidOperationException($"{late.Count} messages were released, not {ReleaseCount}.");
        var seconds = (allReleasedAt - due) / 1000.0;
        return string.Create(CultureInfo.InvariantCulture,
            $"| to a {(kind == TargetKind.Topic ? "topic (4 partitions)" : "queue (4 partitions, through the default exchange)")} | {ReleaseCount:N0} | {seconds:N2} | {ReleaseCount / seconds:N0} | {late[0]} | {Percentile(late, 0.50)} | {Percentile(late, 0.99)} | {late[^1]} |");
    }

    private static long Percentile(List<long> sorted, double p) => sorted[Math.Min(sorted.Count - 1, (int)Math.Ceiling(p * sorted.Count) - 1)];

    // ---- Rebuild ----

    private static async Task<string> RebuildRowAsync(int waiting)
    {
        await using var first = await BenchmarkBroker.StartAsync();
        first.KeepFiles = true;
        var target = await first.CreateTopicAsync("waiting", 1);
        await WriteWaitingAsync(first, new ScheduleTarget.Topic("waiting"), TargetKind.Topic, target.Id, waiting, DateTimeOffset.UtcNow.AddDays(1).ToUnixTimeMilliseconds());
        var directory = first.Directory;
        await first.DisposeAsync();

        // The first restart writes the audit rows of the batch-written messages; the second is a plain restart.
        var reconciling = await BenchmarkBroker.StartAsync(directory);
        reconciling.KeepFiles = true;
        await reconciling.DisposeAsync();
        await using var broker = await BenchmarkBroker.StartAsync(directory);
        var scheduler = broker.Services.GetRequiredService<MessageScheduler>();
        if (scheduler.PendingCount != waiting)
            throw new InvalidOperationException($"{scheduler.PendingCount} messages wait, not {waiting}.");
        var ms = scheduler.RebuildDuration.TotalMilliseconds;
        return string.Create(CultureInfo.InvariantCulture, $"| after a restart | {waiting:N0} | {ms:N0} | {ms * 1000 / waiting:N2} |");
    }

    /// <summary>Schedules one message (which creates the delay log), then writes the rest as waiting records in batches.</summary>
    private static async Task WriteWaitingAsync(BenchmarkBroker broker, ScheduleTarget target, TargetKind kind, Guid targetId, int count, long dueMs)
    {
        await broker.ScopedAsync<SchedulingCommands, Crossdock.Contracts.Result<Scheduled, SchedulingError>>(c => c.HandleAsync(
            new ScheduleMessage(target, new AppendRecord(Encoding.UTF8.GetBytes(Key(0)), "0"u8.ToArray()), new DeliveryTime.At(DateTimeOffset.FromUnixTimeMilliseconds(dueMs)))));
        var scheduler = broker.Services.GetRequiredService<MessageScheduler>();
        var log = scheduler.DelayLog!;
        var time = TimeProvider.System;
        for (var start = 1; start < count; start += 1_000)
        {
            var batch = Enumerable.Range(start, Math.Min(1_000, count - start)).Select(i => DelayFormat.Schedule(new ScheduledEnvelope(
                BrokerIds.New(time), kind, targetId, dueMs, Encoding.UTF8.GetBytes(Key(i % Keys)), Encoding.UTF8.GetBytes(i.ToString(CultureInfo.InvariantCulture)), [],
                null, null, null, null, "benchmark"))).ToList();
            var result = await log.PublishAsync(batch);
            if (result.IsFailure)
                throw new InvalidOperationException(result.Error.Message);
        }
    }

    // ---- Priority and TTL on delivery ----

    private static async Task<string> QueueDrainRowAsync(bool lanes)
    {
        await using var broker = await BenchmarkBroker.StartAsync();
        var name = lanes ? "with-lanes" : "no-lanes";
        await broker.ExchangeAsync(c => c.HandleAsync(new DeclareQueue(name, 1, new LogConfig { SegmentBytes = 32 * 1024 * 1024 }, Lanes: lanes ? LaneWeights.Default : null)));
        await broker.GroupAsync(c => c.HandleAsync(new CreateGroup(name + "-group")));
        await broker.GroupAsync(c => c.HandleAsync(new Subscribe(name + "-group", new SubscriptionTarget.Queue(name))));
        var queue = broker.Exchanges.FindQueue(name)!;
        // The pointers are written straight to the queue (as the exchange writes them), so the setup is fast; the
        // messages they point at are one stored message per key.
        var positions = new List<Exchanges.StoreOnce.ExchangePosition>();
        for (var k = 0; k < Keys; k++)
        {
            var routed = await broker.ScopedAsync<ExchangeCommands, Crossdock.Contracts.Result<Routed, ExchangeError>>(c => c.HandleAsync(
                new PublishToExchange("", name, new AppendRecord(Encoding.UTF8.GetBytes(Key(k)), "m"u8.ToArray()))));
            positions.Add(new Exchanges.StoreOnce.ExchangePosition(routed.Value.ExchangePartitionId, routed.Value.ExchangeOffset));
        }

        var lanesOf = new[] { PriorityLane.High, PriorityLane.Normal, PriorityLane.Normal, PriorityLane.Low };
        for (var start = 0; start < DrainCount - Keys; start += 1_000)
        {
            var batch = Enumerable.Range(start, 1_000).Select(i =>
            {
                var lane = lanesOf[i % lanesOf.Length];
                var headers = lanes && lane != PriorityLane.Normal ? new[] { new RecordHeader(ReservedHeaders.Lane, ReservedHeaders.EncodeLane(lane)) } : null;
                return Exchanges.StoreOnce.PointerRecord.For(positions[i % Keys], Encoding.UTF8.GetBytes(Key(i % Keys)), 0, headers);
            }).ToList();
            await queue.Topic.PublishAsync(batch, default, RecordBatch.PointerBatch);
        }

        var member = await broker.JoinAsync(name + "-group");
        var seconds = await DrainAsync(member, DrainCount);
        return string.Create(CultureInfo.InvariantCulture, $"| queue {(lanes ? "with 3 lanes (4:2:1; 1 in 4 high, 1 in 4 low)" : "without lanes")} | {DrainCount:N0} | {seconds:N2} | {DrainCount / seconds:N0} |");
    }

    private static async Task<string> TopicDrainRowAsync(bool ttl)
    {
        await using var broker = await BenchmarkBroker.StartAsync();
        var name = ttl ? "with-ttl" : "no-ttl";
        var topic = await broker.CreateTopicAsync(name, 1);
        await broker.GroupAsync(c => c.HandleAsync(new CreateGroup(name + "-group")));
        await broker.GroupAsync(c => c.HandleAsync(new Subscribe(name + "-group", new SubscriptionTarget.Topic(name))));
        for (var start = 0; start < DrainCount; start += 1_000)
        {
            var batch = Enumerable.Range(start, 1_000).Select(i => new AppendRecord(Encoding.UTF8.GetBytes(Key(i % Keys)), "m"u8.ToArray())).ToList();
            await topic.PublishAsync(batch, default, expiry: ttl ? new ExpiryStamp((long)TimeSpan.FromHours(1).TotalMilliseconds) : default);
        }

        var member = await broker.JoinAsync(name + "-group");
        var seconds = await DrainAsync(member, DrainCount);
        return string.Create(CultureInfo.InvariantCulture, $"| topic {(ttl ? "where every message has an expiry (none expired)" : "without TTL")} | {DrainCount:N0} | {seconds:N2} | {DrainCount / seconds:N0} |");
    }

    /// <summary>Polls and acks until <paramref name="count"/> messages are processed; returns the seconds it took.</summary>
    private static async Task<double> DrainAsync(GroupMember member, int count)
    {
        var start = Stopwatch.GetTimestamp();
        var done = 0;
        while (done < count)
        {
            var leased = await member.PollAsync(10_000, TimeSpan.FromMilliseconds(5), CancellationToken.None);
            if (leased.IsFailure)
                throw new InvalidOperationException(leased.Error.Message);
            if (leased.Value.Count == 0)
                continue;
            var acked = await member.AckAsync(leased.Value);
            if (acked.IsFailure)
                throw new InvalidOperationException(acked.Error.Message);
            done += leased.Value.Count;
        }

        var seconds = Stopwatch.GetElapsedTime(start).TotalSeconds;
        member.Leave();
        return seconds;
    }

    private static IEnumerable<LogRecord> Read(PartitionLog log)
    {
        var offset = log.LogStartOffset;
        while (offset < log.LogEndOffset)
        {
            var read = log.Read(offset).Value;
            foreach (var record in read.Records.Where(r => r.Offset >= offset && !r.IsReserved))
                yield return record;
            if (read.NextOffset <= offset)
                yield break;
            offset = read.NextOffset;
        }
    }
}
