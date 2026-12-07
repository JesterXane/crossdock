using System.Diagnostics;
using System.Globalization;
using BenchmarkDotNet.Environments;
using Crossdock.Messaging.Storage;

namespace Crossdock.Messaging.Benchmarks;

/// <summary>
/// Append latency percentiles. BenchmarkDotNet reports statistics per iteration, not per append, so this times every single
/// append with the high-resolution clock instead: after a warm-up, N appends per case, then p50, p99, p99.9 and max.
/// </summary>
/// <remarks>
/// The table is printed, and also written as a report in BenchmarkDotNet's GitHub Markdown layout (the environment in a
/// fenced block, then the table) next to BenchmarkDotNet's own reports, as <see cref="ReportPath"/>. TermRecord's
/// <c>render --markdown</c> reads both kinds.
/// </remarks>
internal static class AppendLatency
{
    /// <summary>Where the report is written, relative to the current directory (BenchmarkDotNet's default results folder).</summary>
    public const string ReportPath = "BenchmarkDotNet.Artifacts/results/Crossdock.Messaging.Benchmarks.AppendLatency-report-github.md";

    public static void Run()
    {
        var table = new List<string>
        {
            "| Fsync | Batch size | Appends | p50 (us) | p99 (us) | p99.9 (us) | max (us) | Records/s |",
            "| -- | --: | --: | --: | --: | --: | --: | --: |",
        };
        foreach (var line in table)
            Console.WriteLine(line);

        void Row(string line)
        {
            Console.WriteLine(line);
            table.Add(line);
        }

        Row(Measure("OS", FsyncPolicy.OperatingSystem, batchSize: 1, appends: 200_000));
        Row(Measure("OS", FsyncPolicy.OperatingSystem, batchSize: 10, appends: 100_000));
        Row(Measure("OS", FsyncPolicy.OperatingSystem, batchSize: 100, appends: 20_000));
        Row(Measure("before ack", FsyncPolicy.BeforeAcknowledgement, batchSize: 1, appends: 2_000));
        Row(Measure("before ack", FsyncPolicy.BeforeAcknowledgement, batchSize: 100, appends: 2_000));

        var report = new List<string> { "```", "" };
        report.AddRange(HostEnvironmentInfo.GetCurrent().ToFormattedString());
        report.Add("Every append timed with the high-resolution clock after a warm-up; times in microseconds.");
        report.AddRange(["", "```"]);
        report.AddRange(table);
        Directory.CreateDirectory(Path.GetDirectoryName(ReportPath)!);
        File.WriteAllLines(ReportPath, report);
        Console.WriteLine();
        Console.WriteLine($"Report: {Path.GetFullPath(ReportPath)}");
    }

    private static string Measure(string fsyncName, FsyncPolicy fsync, int batchSize, int appends)
    {
        var directory = BenchmarkLogs.NewDirectory();
        try
        {
            using var log = PartitionLog.Open(directory, BenchmarkLogs.Config(fsync), TimeProvider.System);
            var batches = BenchmarkLogs.Batches(batchSize, Math.Min(appends, 10_000) * batchSize);
            // Warm-up: about a second (at most 1,000,000 records), so tiered JIT reaches optimized code; with fsync, 200 appends.
            var warmUp = Stopwatch.StartNew();
            var warmUpAppends = fsync is FsyncPolicy.LeftToOperatingSystem ? 1_000_000 / batchSize : 200;
            for (var i = 0; i < warmUpAppends && warmUp.ElapsedMilliseconds < 1_000; i++)
                log.Append(batches[i % batches.Length]);

            var ticks = new long[appends];
            var total = Stopwatch.StartNew();
            for (var i = 0; i < appends; i++)
            {
                var start = Stopwatch.GetTimestamp();
                log.Append(batches[i % batches.Length]);
                ticks[i] = Stopwatch.GetTimestamp() - start;
            }

            total.Stop();
            Array.Sort(ticks);
            return string.Create(CultureInfo.InvariantCulture,
                $"| {fsyncName} | {batchSize} | {appends:N0} | {Micros(ticks, 0.50):N1} | {Micros(ticks, 0.99):N1} | {Micros(ticks, 0.999):N1} | {Micros(ticks, 1):N1} | {appends * (double)batchSize / total.Elapsed.TotalSeconds:N0} |");
        }
        finally
        {
            BenchmarkLogs.Delete(directory);
        }
    }

    private static double Micros(long[] sorted, double percentile)
    {
        var index = Math.Clamp((int)Math.Ceiling(percentile * sorted.Length) - 1, 0, sorted.Length - 1);
        return sorted[index] * 1_000_000.0 / Stopwatch.Frequency;
    }
}
