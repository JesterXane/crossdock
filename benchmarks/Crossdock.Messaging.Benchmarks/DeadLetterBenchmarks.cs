using System.Diagnostics;
using System.Globalization;
using System.Text;
using BenchmarkDotNet.Environments;
using Crossdock.Messaging.Broker;
using Crossdock.Messaging.Groups;
using Crossdock.Messaging.Groups.DeadLetters;
using Crossdock.Messaging.Groups.Retries;
using Crossdock.Messaging.Storage;

namespace Crossdock.Messaging.Benchmarks;

/// <summary>
/// Poison isolation and dead-letter benchmarks (MSG 5), on the module wired as the app wires it, in real time:
/// <list type="bullet">
/// <item>healthy-key throughput: one partition, 1,000 keys × 100 messages; every message of the healthy keys is acked at
/// once. With one poisoned key, that key's first message fails every attempt (the default policy: 5 attempts, 1 s backoff
/// doubling, full jitter) and is dead-lettered; its other 99 messages are held. The time to finish the healthy keys is
/// compared with the same run with no poison;</item>
/// <item>dead-letter append rate: 1,000 keys each give up their first message (a policy of 1 attempt), one nack after
/// another; each nack returns once its letter is appended and fsynced to the DLQ, audited in SQLite, and the source acked;</item>
/// <item>redrive throughput: those 1,000 letters are redriven at once and processed: each ack audits the completion,
/// resolves the letter and resumes its key (its held message is read again and delivered).</item>
/// </list>
/// </summary>
internal static class DeadLetterBenchmarks
{
    public const string ReportPath = "BenchmarkDotNet.Artifacts/results/Crossdock.Messaging.Benchmarks.DeadLetterBenchmarks-report-github.md";

    private const int Keys = 1_000;
    private const int PerKey = 100;
    private const string PoisonKey = "key-0000";

    public static async Task RunAsync()
    {
        var report = new List<string> { "```", "" };
        report.AddRange(HostEnvironmentInfo.GetCurrent().ToFormattedString());
        report.Add("Poison isolation and dead letters (MSG 5), real time. A dead letter is fsynced to its DLQ before the nack returns,");
        report.Add("and audited in SQLite (messaging_dead_letter_*) on the local disk.");
        report.AddRange(["", "```"]);

        await using var broker = await BenchmarkBroker.StartAsync();
        await HealthyRowAsync(broker, poisoned: false, name: "dl-warm-up"); // JIT and caches warm, not reported
        await AddAsync(report, ["| Run | Healthy messages | Healthy keys done (ms) | Healthy messages/s | Poisoned key |", "| -- | --: | --: | --: | -- |"],
            () => HealthyRowAsync(broker, poisoned: false),
            () => HealthyRowAsync(broker, poisoned: true));
        var (appendRow, member) = await AppendRowAsync(broker);
        await AddAsync(report, ["| Dead letters | Letters | Seconds | Letters/s | Mean per letter (ms) |", "| -- | --: | --: | --: | --: |"],
            () => Task.FromResult(appendRow),
            () => RedriveRowAsync(broker, member));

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

    private static async Task<GroupMember> NewGroupAsync(BenchmarkBroker broker, string topic, RetryPolicy? policy = null)
    {
        var group = topic + "-group";
        await broker.GroupAsync(c => c.HandleAsync(new CreateGroup(group)));
        await broker.GroupAsync(c => c.HandleAsync(new Subscribe(group, new SubscriptionTarget.Topic(topic))));
        if (policy is not null)
            await broker.GroupAsync(c => c.HandleAsync(new SetRetryPolicy(group, new SubscriptionTarget.Topic(topic), policy)));
        return await broker.JoinAsync(group);
    }

    private static async Task PublishAsync(TopicLog topic, int keys, int perKey)
    {
        for (var seq = 0; seq < perKey; seq++)
        {
            var round = Enumerable.Range(0, keys)
                .Select(k => new AppendRecord(Encoding.UTF8.GetBytes(Key(k)), Encoding.UTF8.GetBytes(seq.ToString(CultureInfo.InvariantCulture))))
                .ToList();
            await topic.PublishAsync(round);
        }
    }

    // ---- Healthy keys with and without a poisoned key ----

    private static async Task<string> HealthyRowAsync(BenchmarkBroker broker, bool poisoned, string? name = null)
    {
        name ??= poisoned ? "dl-poisoned" : "dl-healthy";
        var topic = await broker.CreateTopicAsync(name, 1);
        await PublishAsync(topic, Keys, PerKey);
        var member = await NewGroupAsync(broker, name);
        var healthy = (Keys - 1) * PerKey;
        var done = 0;
        var poisonAttempts = 0;
        var start = Stopwatch.GetTimestamp();
        double healthyMs = 0;
        while (healthyMs == 0 || (poisoned && poisonAttempts < RetryPolicy.Default.MaxAttempts))
        {
            var leased = Ok(await member.PollAsync(10_000, TimeSpan.FromMilliseconds(5)));
            var acks = new List<GroupDelivery>();
            foreach (var delivery in leased)
            {
                if (poisoned && Encoding.UTF8.GetString(delivery.Message.Key!) == PoisonKey && delivery.Message.Value is [(byte)'0'])
                {
                    poisonAttempts++;
                    Ok(await member.NackAsync(delivery, reason: "cannot parse"));
                }
                else
                {
                    acks.Add(delivery);
                }
            }

            if (acks.Count > 0)
            {
                Ok(await member.AckAsync(acks));
                done += acks.Count(d => Encoding.UTF8.GetString(d.Message.Key!) != PoisonKey);
                if (done == healthy && healthyMs == 0)
                    healthyMs = Stopwatch.GetElapsedTime(start).TotalMilliseconds;
            }
        }

        var totalMs = Stopwatch.GetElapsedTime(start).TotalMilliseconds;
        member.Leave();
        var poison = poisoned
            ? string.Create(CultureInfo.InvariantCulture, $"dead-lettered after {poisonAttempts} attempts at {totalMs / 1000:N1} s; 99 messages held")
            : "none";
        return string.Create(CultureInfo.InvariantCulture,
            $"| {(poisoned ? "one poisoned key" : "no poison")} | {healthy:N0} | {healthyMs:N0} | {healthy / (healthyMs / 1000):N0} | {poison} |");
    }

    // ---- Dead-letter append rate and redrive throughput ----

    private static async Task<(string Row, GroupMember Member)> AppendRowAsync(BenchmarkBroker broker)
    {
        var topic = await broker.CreateTopicAsync("dl-append", 1);
        await PublishAsync(topic, Keys, 2);
        var member = await NewGroupAsync(broker, "dl-append", RetryPolicy.Default with { MaxAttempts = 1 });
        var first = Ok(member.Poll(10_000)).Where(d => d.Message.Value is [(byte)'0']).ToList();
        if (first.Count != Keys)
            throw new InvalidOperationException($"{first.Count} first messages leased.");

        var start = Stopwatch.GetTimestamp();
        foreach (var delivery in first)
            Ok(await member.NackAsync(delivery, reason: "cannot parse"));
        var seconds = Stopwatch.GetElapsedTime(start).TotalSeconds;
        return (Rate("appended (nack to fsynced, audited letter)", Keys, seconds), member);
    }

    private static async Task<string> RedriveRowAsync(BenchmarkBroker broker, GroupMember member)
    {
        var start = Stopwatch.GetTimestamp();
        await broker.DeadLettersAsync(c => c.HandleAsync(new RedriveDeadLetters(member.Group, DeadLetterTarget.Topic("dl-append"), DeadLetterFilter.All)));
        var letters = 0;
        var held = 0;
        while (letters < Keys || held < Keys)
        {
            var leased = Ok(await member.PollAsync(10_000, TimeSpan.FromMilliseconds(5)));
            if (leased.Count == 0)
                continue;
            Ok(await member.AckAsync(leased));
            letters += leased.Count(d => d.Redrive is not null);
            held += leased.Count(d => d.Redrive is null);
        }

        var seconds = Stopwatch.GetElapsedTime(start).TotalSeconds;
        member.Leave();
        return Rate("redriven and processed (each resumes its key's held message)", Keys, seconds);
    }

    private static string Rate(string label, int letters, double seconds) => string.Create(CultureInfo.InvariantCulture,
        $"| {label} | {letters:N0} | {seconds:N2} | {letters / seconds:N0} | {seconds * 1000 / letters:N2} |");

    private static T Ok<T>(Crossdock.Contracts.Result<T, ConsumerError> result) where T : notnull =>
        result.IsSuccess ? result.Value : throw new InvalidOperationException(result.Error.Message);
}
