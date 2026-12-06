using System.Diagnostics;
using System.Globalization;
using BenchmarkDotNet.Environments;
using Crossdock.Messaging.Broker;
using Crossdock.Messaging.Storage;
using Crossdock.Messaging.Topics;

namespace Crossdock.Messaging.Benchmarks;

/// <summary>
/// Split latency: the time from the SplitPartition command to its children being active (the command returns once the new
/// routing map is published). Each case splits 2 ways, over and over, the oldest active partition of one topic, after a
/// warm-up; once with no traffic and once while a producer publishes keyed batches of 100 the whole time.
/// </summary>
/// <remarks>Written like the append latency report: printed, and as a GitHub Markdown report TermRecord can render.</remarks>
internal static class SplitLatency
{
    public const string ReportPath = "BenchmarkDotNet.Artifacts/results/Crossdock.Messaging.Benchmarks.SplitLatency-report-github.md";

    private const int Splits = 300;

    public static async Task RunAsync()
    {
        var table = new List<string>
        {
            "| Traffic | Splits | p50 (ms) | p99 (ms) | max (ms) | Records published meanwhile |",
            "| -- | --: | --: | --: | --: | --: |",
        };
        foreach (var line in table)
            Console.WriteLine(line);

        await using var broker = await BenchmarkBroker.StartAsync();
        foreach (var underLoad in new[] { false, true })
        {
            var row = await MeasureAsync(broker, underLoad);
            Console.WriteLine(row);
            table.Add(row);
        }

        var report = new List<string> { "```", "" };
        report.AddRange(HostEnvironmentInfo.GetCurrent().ToFormattedString());
        report.Add("Each SplitPartition command timed from call to return (children active), after a warm-up; 2-way splits; SQLite metadata on the local disk.");
        report.AddRange(["", "```"]);
        report.AddRange(table);
        Directory.CreateDirectory(Path.GetDirectoryName(ReportPath)!);
        await File.WriteAllLinesAsync(ReportPath, report);
        Console.WriteLine();
        Console.WriteLine($"Report: {Path.GetFullPath(ReportPath)}");
    }

    private static async Task<string> MeasureAsync(BenchmarkBroker broker, bool underLoad)
    {
        var name = underLoad ? "split-loaded" : "split-idle";
        var topic = await broker.CreateTopicAsync(name, 1, segmentBytes: 1024 * 1024);
        using var stop = new CancellationTokenSource();
        long published = 0;
        var producer = underLoad
            ? Task.Run(async () =>
            {
                var batches = BenchmarkLogs.Batches(100, 100_000);
                var i = 0;
                while (!stop.IsCancellationRequested)
                {
                    await topic.PublishAsync(batches[i++ % batches.Length]);
                    Interlocked.Add(ref published, 100);
                }
            })
            : Task.CompletedTask;

        // Warm-up: 20 splits.
        for (var i = 0; i < 20; i++)
            await SplitOldestAsync(broker, topic);

        var countBefore = Interlocked.Read(ref published);
        var ticks = new long[Splits];
        for (var i = 0; i < Splits; i++)
        {
            var start = Stopwatch.GetTimestamp();
            await SplitOldestAsync(broker, topic);
            ticks[i] = Stopwatch.GetTimestamp() - start;
        }

        var meanwhile = Interlocked.Read(ref published) - countBefore;
        await stop.CancelAsync();
        await producer;
        Array.Sort(ticks);
        return string.Create(CultureInfo.InvariantCulture,
            $"| {(underLoad ? "producer running" : "none")} | {Splits} | {Millis(ticks, 0.50):N2} | {Millis(ticks, 0.99):N2} | {Millis(ticks, 1):N2} | {meanwhile:N0} |");
    }

    private static async Task SplitOldestAsync(BenchmarkBroker broker, TopicLog topic)
    {
        var oldest = topic.Layout.Active.OrderBy(p => p.CreatedAt).ThenBy(p => p.Id).First();
        var result = await broker.CommandAsync(c => c.HandleAsync(new SplitPartition(topic.Name, oldest.Id)));
        if (result.IsFailure)
            throw new InvalidOperationException(result.Error.Message);
    }

    private static double Millis(long[] sorted, double percentile)
    {
        var index = Math.Clamp((int)Math.Ceiling(percentile * sorted.Length) - 1, 0, sorted.Length - 1);
        return sorted[index] * 1000.0 / Stopwatch.Frequency;
    }
}
