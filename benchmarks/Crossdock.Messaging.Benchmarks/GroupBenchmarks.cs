using System.Diagnostics;
using System.Globalization;
using System.Text;
using BenchmarkDotNet.Environments;
using Crossdock.Messaging.Groups;
using Crossdock.Messaging.Storage;

namespace Crossdock.Messaging.Benchmarks;

/// <summary>
/// Consumer group benchmarks (MSG 4), on the module wired as the app wires it, in real time:
/// <list type="bullet">
/// <item>acks per second: 100,000 messages in one partition, leased 1,000 at a time and acked one per call in sequence,
/// one per call with all of a batch's acks in flight together (they share group-commit writes), or 100 per call;</item>
/// <item>key-parallel against partition-serial with one slow key: one partition holds 999 fast keys and one slow key, 10
/// messages each; a slow message takes 100 ms and a fast one no time. Key-parallel is the group (every key in flight at
/// once); partition-serial reads the partition in offset order and handles one message at a time, as a Kafka-style consumer
/// does;</item>
/// <item>rebalance pause: a member consumes 4 partitions with a steady producer; a second member joins and leaves 50 times.
/// The pause of a moved partition is from its revocation to its handover; the gap of a kept partition is the longest time
/// between two of its deliveries while the rebalance runs.</item>
/// </list>
/// </summary>
/// <remarks>Written like the split latency report: printed, and as a GitHub Markdown report TermRecord can render.</remarks>
internal static class GroupBenchmarks
{
    public const string ReportPath = "BenchmarkDotNet.Artifacts/results/Crossdock.Messaging.Benchmarks.GroupBenchmarks-report-github.md";

    public static async Task RunAsync()
    {
        var report = new List<string> { "```", "" };
        report.AddRange(HostEnvironmentInfo.GetCurrent().ToFormattedString());
        report.Add("Consumer groups (MSG 4), real time, offsets in the compacted __consumer_offsets topic, SQLite metadata on the local disk.");
        report.Add("Offsets writes: appends to __consumer_offsets (group commit merges concurrent acks). Rebalance pause: revocation to handover, on the broker clock (1 ms resolution).");
        report.AddRange(["", "```"]);

        await using var broker = await BenchmarkBroker.StartAsync();
        await AddAsync(report, ["| Acks | Messages | Seconds | Acks/s | Offsets writes |", "| -- | --: | --: | --: | --: |"],
            () => AckRowAsync(broker, "one per call, in sequence", 1, concurrent: false),
            () => AckRowAsync(broker, "one per call, 1,000 concurrent callers", 1, concurrent: true),
            () => AckRowAsync(broker, "100 per call", 100, concurrent: false));
        await AddAsync(report, ["| Consumer | Messages | Fast keys done (ms) | All done (ms) | Messages/s |", "| -- | --: | --: | --: | --: |"],
            () => KeyParallelRowAsync(broker),
            () => PartitionSerialRowAsync(broker));
        await AddAsync(report, ["| Rebalances | Moved partitions | Pause p50 (ms) | Pause p99 (ms) | Pause max (ms) | Kept-partition gap max (ms) |", "| --: | --: | --: | --: | --: | --: |"],
            () => RebalanceRowAsync(broker));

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
            var line = await row(); // one at a time: rows never run together
            Console.WriteLine(line);
            report.Add(line);
        }

        Console.WriteLine();
    }

    private static async Task<GroupMember> NewGroupAsync(BenchmarkBroker broker, string topic, ConsumerGroupSettings? settings = null)
    {
        var group = topic + "-group";
        await broker.GroupAsync(c => c.HandleAsync(new CreateGroup(group, settings)));
        await broker.GroupAsync(c => c.HandleAsync(new Subscribe(group, new SubscriptionTarget.Topic(topic))));
        return await broker.JoinAsync(group);
    }

    // ---- Acks per second ----

    private static async Task<string> AckRowAsync(BenchmarkBroker broker, string label, int perCall, bool concurrent)
    {
        const int messages = 100_000;
        var name = $"acks-{perCall}-{(concurrent ? "c" : "s")}";
        var topic = await broker.CreateTopicAsync(name, 1);
        foreach (var batch in BenchmarkLogs.Batches(100, messages))
            await topic.PublishAsync(batch);
        var member = await NewGroupAsync(broker, name);
        var writesBefore = broker.Coordinator.Offsets.Appends;

        var start = Stopwatch.GetTimestamp();
        var acked = 0;
        while (acked < messages)
        {
            var leased = Ok(member.Poll(1_000));
            if (leased.Count == 0)
                continue;
            if (concurrent)
                await Task.WhenAll(leased.Select(d => Task.Run(() => member.AckAsync(d))));
            else
            {
                foreach (var chunk in leased.Chunk(perCall))
                    Ok(await member.AckAsync(chunk));
            }

            acked += leased.Count;
        }

        var seconds = Stopwatch.GetElapsedTime(start).TotalSeconds;
        var writes = broker.Coordinator.Offsets.Appends - writesBefore;
        member.Leave();
        return string.Create(CultureInfo.InvariantCulture, $"| {label} | {messages:N0} | {seconds:N2} | {messages / seconds:N0} | {writes:N0} |");
    }

    // ---- Key-parallel against partition-serial with one slow key ----

    private const int FastKeys = 999;
    private const int PerKey = 10;
    private static readonly TimeSpan SlowWork = TimeSpan.FromMilliseconds(100);
    private const string SlowKey = "slow";

    private static async Task SlowKeyTopicAsync(BenchmarkBroker broker, string name)
    {
        var topic = await broker.CreateTopicAsync(name, 1);
        for (var seq = 0; seq < PerKey; seq++)
        {
            var round = new List<AppendRecord> { Record(SlowKey, seq) };
            round.AddRange(Enumerable.Range(0, FastKeys).Select(k => Record($"fast-{k:D3}", seq)));
            await topic.PublishAsync(round);
        }
    }

    private static AppendRecord Record(string key, int seq) =>
        new(Encoding.UTF8.GetBytes(key), Encoding.UTF8.GetBytes(seq.ToString(CultureInfo.InvariantCulture)));

    private static async Task<string> KeyParallelRowAsync(BenchmarkBroker broker)
    {
        await SlowKeyTopicAsync(broker, "hol-group");
        var member = await NewGroupAsync(broker, "hol-group");
        const int total = (FastKeys + 1) * PerKey;
        var start = Stopwatch.GetTimestamp();
        var done = 0;
        var fastDone = 0;
        double fastMs = 0;
        var slow = new List<Task>();
        while (Volatile.Read(ref done) < total)
        {
            var leased = Ok(await member.PollAsync(10_000, TimeSpan.FromMilliseconds(5)));
            var fast = new List<GroupDelivery>();
            foreach (var delivery in leased)
            {
                if (Encoding.UTF8.GetString(delivery.Message.Key!) == SlowKey)
                {
                    slow.Add(Task.Run(async () =>
                    {
                        await Task.Delay(SlowWork);
                        Ok(await member.AckAsync(delivery));
                        Interlocked.Increment(ref done);
                    }));
                }
                else
                {
                    fast.Add(delivery);
                }
            }

            if (fast.Count > 0)
            {
                Ok(await member.AckAsync(fast));
                Interlocked.Add(ref done, fast.Count);
                fastDone += fast.Count;
                if (fastDone == FastKeys * PerKey)
                    fastMs = Stopwatch.GetElapsedTime(start).TotalMilliseconds;
            }
        }

        await Task.WhenAll(slow);
        var allMs = Stopwatch.GetElapsedTime(start).TotalMilliseconds;
        member.Leave();
        return Row("key-parallel (consumer group)", total, fastMs, allMs);
    }

    private static async Task<string> PartitionSerialRowAsync(BenchmarkBroker broker)
    {
        await SlowKeyTopicAsync(broker, "hol-serial");
        var reader = (await broker.Broker.OpenReaderAsync("hol-serial"))!;
        const int total = (FastKeys + 1) * PerKey;
        var start = Stopwatch.GetTimestamp();
        var done = 0;
        var fastDone = 0;
        double fastMs = 0;
        while (done < total)
        {
            foreach (var record in reader.Poll())
            {
                if (Encoding.UTF8.GetString(record.Record.Key!) == SlowKey)
                    await Task.Delay(SlowWork);
                else if (++fastDone == FastKeys * PerKey)
                    fastMs = Stopwatch.GetElapsedTime(start).TotalMilliseconds;
                done++;
            }
        }

        return Row("partition-serial (one at a time, in offset order)", total, fastMs, Stopwatch.GetElapsedTime(start).TotalMilliseconds);
    }

    private static string Row(string label, int total, double fastMs, double allMs) => string.Create(CultureInfo.InvariantCulture,
        $"| {label} | {total:N0} | {fastMs:N0} | {allMs:N0} | {total / (allMs / 1000):N0} |");

    // ---- Rebalance pause ----

    private static async Task<string> RebalanceRowAsync(BenchmarkBroker broker)
    {
        const int rebalances = 50;
        var topic = await broker.CreateTopicAsync("rebalance", 4);
        var first = await NewGroupAsync(broker, "rebalance");
        var runtime = broker.Coordinator.Find(first.GroupId)!;
        using var stop = new CancellationTokenSource();
        var lastDelivery = new Dictionary<Guid, long>();
        var gaps = new List<double>();
        var measuring = new HashSet<Guid>();
        var gate = new object();

        var producer = Task.Run(async () =>
        {
            var batches = BenchmarkLogs.Batches(100, 100_000);
            var i = 0;
            while (!stop.IsCancellationRequested)
            {
                await topic.PublishAsync(batches[i++ % batches.Length]);
                await Task.Delay(1);
            }
        });

        async Task ConsumeAsync(GroupMember member, CancellationToken token)
        {
            while (!token.IsCancellationRequested)
            {
                var polled = member.Poll(1_000);
                if (polled.IsFailure)
                    return;
                var now = Stopwatch.GetTimestamp();
                lock (gate)
                {
                    foreach (var partition in polled.Value.Select(d => d.PartitionId).Distinct())
                    {
                        if (measuring.Contains(partition) && lastDelivery.TryGetValue(partition, out var last))
                            gaps.Add(Stopwatch.GetElapsedTime(last, now).TotalMilliseconds);
                        lastDelivery[partition] = now;
                    }
                }

                if (polled.Value.Count > 0)
                    await member.AckAsync(polled.Value, CancellationToken.None);
                else
                    await Task.Delay(1, CancellationToken.None);
            }
        }

        var firstLoop = Task.Run(() => ConsumeAsync(first, stop.Token));
        await Task.Delay(500);
        var handoffsBefore = runtime.Handoffs.Count;
        for (var r = 0; r < rebalances; r++)
        {
            var kept = first.Assignment().Value.Owned;
            lock (gate)
            {
                measuring.Clear();
                measuring.UnionWith(kept);
            }

            var second = await broker.JoinAsync(first.Group);
            using var secondStop = new CancellationTokenSource();
            var secondLoop = Task.Run(() => ConsumeAsync(second, secondStop.Token));
            await Task.Delay(200);
            lock (gate)
            {
                // Only the partitions the first member kept through the join count as kept.
                measuring.IntersectWith(first.Assignment().Value.Owned);
            }

            await secondStop.CancelAsync();
            await secondLoop;
            second.Leave();
            await Task.Delay(100);
        }

        await stop.CancelAsync();
        await producer;
        await firstLoop;
        var pauses = runtime.Handoffs.Skip(handoffsBefore).Where(h => h.From is not null).Select(h => (double)h.PauseMs).Order().ToArray();
        return string.Create(CultureInfo.InvariantCulture,
            $"| {rebalances} | {pauses.Length:N0} | {Percentile(pauses, 0.50):N0} | {Percentile(pauses, 0.99):N0} | {Percentile(pauses, 1):N0} | {(gaps.Count == 0 ? 0 : gaps.Max()):N1} |");
    }

    private static double Percentile(double[] sorted, double percentile) =>
        sorted.Length == 0 ? 0 : sorted[Math.Clamp((int)Math.Ceiling(percentile * sorted.Length) - 1, 0, sorted.Length - 1)];

    private static T Ok<T>(Crossdock.Contracts.Result<T, ConsumerError> result) where T : notnull =>
        result.IsSuccess ? result.Value : throw new InvalidOperationException(result.Error.Message);
}
