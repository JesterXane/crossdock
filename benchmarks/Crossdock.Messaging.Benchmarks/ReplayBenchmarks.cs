using System.Diagnostics;
using System.Globalization;
using System.Text;
using BenchmarkDotNet.Environments;
using Crossdock.Messaging.Broker;
using Crossdock.Messaging.Groups;
using Crossdock.Messaging.Groups.Replay;
using Crossdock.Messaging.Groups.Shadows;
using Crossdock.Messaging.Storage;

namespace Crossdock.Messaging.Benchmarks;

/// <summary>
/// Replay and shadow benchmarks (MSG 6), on the module wired as the app wires it, in real time:
/// <list type="bullet">
/// <item>replay throughput: 4 partitions, 1,000 keys × 100 messages; a group processes them all (first pass), then is
/// rewound to earliest with the RewindGroup command and processes them all again (the replay, rewind command included);</item>
/// <item>shadow overhead: the live group's throughput on the same load with no shadow, and with a shadow whose member
/// consumes at the same time, and with a shadow but no shadow member (so the live group's cost of recording its results is
/// seen alone). With a shadow, each handler emits one result per message to its group's sink (one publish each); with no
/// shadow, EmitResultAsync records nothing.</item>
/// </list>
/// Each handler acks in batches of what one poll returns (at most one message per key).
/// </summary>
internal static class ReplayBenchmarks
{
    public const string ReportPath = "BenchmarkDotNet.Artifacts/results/Crossdock.Messaging.Benchmarks.ReplayBenchmarks-report-github.md";

    private const int Keys = 1_000;
    private const int PerKey = 100;
    private const int Total = Keys * PerKey;

    public static async Task RunAsync()
    {
        var report = new List<string> { "```", "" };
        report.AddRange(HostEnvironmentInfo.GetCurrent().ToFormattedString());
        report.Add("Replay and shadows (MSG 6), real time. Acks are appended to __consumer_offsets before they return; results to");
        report.Add("the hidden result topics (operating-system fsync).");
        report.AddRange(["", "```"]);

        await using var broker = await BenchmarkBroker.StartAsync();
        await LiveRowAsync(broker, shadow: false, name: "rp-warm-up"); // JIT and caches warm, not reported
        await AddAsync(report, ["| Replay | Messages | Seconds | Messages/s |", "| -- | --: | --: | --: |"], () => ReplayRowsAsync(broker));
        await AddAsync(report, ["| Live group | Messages | Seconds | Live messages/s | Shadow processed |", "| -- | --: | --: | --: | --: |"],
            async () => [await LiveRowAsync(broker, shadow: false)],
            async () => [await LiveRowAsync(broker, shadow: true, shadowConsumes: false)],
            async () => [await LiveRowAsync(broker, shadow: true)]);

        Directory.CreateDirectory(Path.GetDirectoryName(ReportPath)!);
        await File.WriteAllLinesAsync(ReportPath, report);
        Console.WriteLine();
        Console.WriteLine($"Report: {Path.GetFullPath(ReportPath)}");
    }

    private static async Task AddAsync(List<string> report, string[] header, params Func<Task<IReadOnlyList<string>>>[] rows)
    {
        report.Add("");
        report.AddRange(header);
        foreach (var line in header)
            Console.WriteLine(line);
        foreach (var row in rows)
        {
            foreach (var line in await row())
            {
                Console.WriteLine(line);
                report.Add(line);
            }
        }

        Console.WriteLine();
    }

    private static string Key(int k) => "key-" + k.ToString("D4", CultureInfo.InvariantCulture);

    private static async Task<TopicLog> LoadAsync(BenchmarkBroker broker, string name)
    {
        var topic = await broker.CreateTopicAsync(name, 4);
        for (var seq = 0; seq < PerKey; seq++)
        {
            await topic.PublishAsync([.. Enumerable.Range(0, Keys)
                .Select(k => new AppendRecord(Encoding.UTF8.GetBytes(Key(k)), Encoding.UTF8.GetBytes(seq.ToString(CultureInfo.InvariantCulture))))]);
        }

        return topic;
    }

    /// <summary>Polls and acks until <paramref name="count"/> messages are processed; emits a result for each when asked.</summary>
    private static async Task ProcessAsync(GroupMember member, int count, bool emit, CancellationToken cancellationToken = default)
    {
        var done = 0;
        while (done < count && !cancellationToken.IsCancellationRequested)
        {
            var leased = Ok(await member.PollAsync(10_000, TimeSpan.FromMilliseconds(5), CancellationToken.None));
            if (leased.Count == 0)
                continue;
            if (emit)
            {
                foreach (var delivery in leased)
                    Ok(await member.EmitResultAsync(delivery, delivery.Message.Key, delivery.Message.Value));
            }

            Ok(await member.AckAsync(leased));
            done += leased.Count;
        }
    }

    private static async Task<IReadOnlyList<string>> ReplayRowsAsync(BenchmarkBroker broker)
    {
        await LoadAsync(broker, "rp-replay");
        await broker.GroupAsync(c => c.HandleAsync(new CreateGroup("rp-replay-group")));
        await broker.GroupAsync(c => c.HandleAsync(new Subscribe("rp-replay-group", new SubscriptionTarget.Topic("rp-replay"))));
        var member = await broker.JoinAsync("rp-replay-group");

        var start = Stopwatch.GetTimestamp();
        await ProcessAsync(member, Total, emit: false);
        var first = Stopwatch.GetElapsedTime(start).TotalSeconds;

        start = Stopwatch.GetTimestamp();
        var rewound = await broker.ScopedAsync<ReplayCommands, Crossdock.Contracts.Result<GroupRewound, ReplayError>>(c =>
            c.HandleAsync(new RewindGroup("rp-replay-group", new SubscriptionTarget.Topic("rp-replay"), new RewindTo.Earliest())));
        if (rewound.IsFailure)
            throw new InvalidOperationException(rewound.Error.Message);
        await ProcessAsync(member, Total, emit: false);
        var replay = Stopwatch.GetElapsedTime(start).TotalSeconds;
        member.Leave();
        return [Row("first pass", first), Row("replay from earliest (rewind command included)", replay)];
    }

    private static async Task<string> LiveRowAsync(BenchmarkBroker broker, bool shadow, bool shadowConsumes = true, string? name = null)
    {
        name ??= !shadow ? "rp-no-shadow" : shadowConsumes ? "rp-with-shadow" : "rp-idle-shadow";
        var group = name + "-group";
        await broker.CreateTopicAsync(name, 4);
        await broker.GroupAsync(c => c.HandleAsync(new CreateGroup(group)));
        await broker.GroupAsync(c => c.HandleAsync(new Subscribe(group, new SubscriptionTarget.Topic(name))));
        if (shadow)
        {
            var created = await broker.ScopedAsync<ShadowCommands, Crossdock.Contracts.Result<ShadowCreated, ShadowError>>(c =>
                c.HandleAsync(new CreateShadow(group, group + "-shadow")));
            if (created.IsFailure)
                throw new InvalidOperationException(created.Error.Message);
        }

        var live = await broker.JoinAsync(group);
        var shadowMember = shadow && shadowConsumes ? await broker.JoinAsync(group + "-shadow") : null;
        var topic = (await broker.Broker.GetTopicAsync(name))!;
        for (var seq = 0; seq < PerKey; seq++)
        {
            await topic.PublishAsync([.. Enumerable.Range(0, Keys)
                .Select(k => new AppendRecord(Encoding.UTF8.GetBytes(Key(k)), Encoding.UTF8.GetBytes(seq.ToString(CultureInfo.InvariantCulture))))]);
        }

        using var stop = new CancellationTokenSource();
        var shadowTask = shadowMember is null ? Task.CompletedTask : Task.Run(() => ProcessAsync(shadowMember, Total, emit: true, stop.Token));
        var start = Stopwatch.GetTimestamp();
        await ProcessAsync(live, Total, emit: true);
        var seconds = Stopwatch.GetElapsedTime(start).TotalSeconds;
        await shadowTask;
        live.Leave();
        shadowMember?.Leave();
        return string.Create(CultureInfo.InvariantCulture,
            $"| {(!shadow ? "no shadow" : shadowConsumes ? "with a shadow consuming at the same time" : "with a shadow, no shadow member (live results only)")} | {Total:N0} | {seconds:N2} | {Total / seconds:N0} | {(shadowMember is null ? "-" : Total.ToString("N0", CultureInfo.InvariantCulture))} |");
    }

    private static string Row(string label, double seconds) =>
        string.Create(CultureInfo.InvariantCulture, $"| {label} | {Total:N0} | {seconds:N2} | {Total / seconds:N0} |");

    private static T Ok<T>(Crossdock.Contracts.Result<T, ConsumerError> result) where T : notnull =>
        result.IsSuccess ? result.Value : throw new InvalidOperationException(result.Error.Message);
}
