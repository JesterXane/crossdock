using System.Diagnostics;
using System.Globalization;

namespace Crossdock.Messaging.Competitors.Harness;

internal static class Stats
{
    public static double Ms(long ticks) => ticks * 1000.0 / Stopwatch.Frequency;

    /// <summary>Nearest-rank percentile of an unsorted sample (NaN when empty).</summary>
    public static double Percentile(IEnumerable<double> values, double p)
    {
        var sorted = values.Where(v => !double.IsNaN(v)).OrderBy(v => v).ToArray();
        return sorted.Length == 0 ? double.NaN : sorted[Math.Clamp((int)Math.Ceiling(p * sorted.Length) - 1, 0, sorted.Length - 1)];
    }

    public static double Median(IEnumerable<double> values)
    {
        var sorted = values.Where(v => !double.IsNaN(v)).OrderBy(v => v).ToArray();
        if (sorted.Length == 0)
            return double.NaN;
        return sorted.Length % 2 == 1 ? sorted[sorted.Length / 2] : (sorted[sorted.Length / 2 - 1] + sorted[sorted.Length / 2]) / 2;
    }

    /// <summary>"median (min–max)" over runs.</summary>
    public static string Spread(IEnumerable<double> runs, string format)
    {
        var values = runs.Where(v => !double.IsNaN(v)).ToArray();
        return values.Length == 0
            ? "n/a"
            : $"{Median(values).ToString(format, CultureInfo.InvariantCulture)} ({values.Min().ToString(format, CultureInfo.InvariantCulture)}–{values.Max().ToString(format, CultureInfo.InvariantCulture)})";
    }
}

/// <summary>One measured run of a product.</summary>
internal sealed record RunResult(
    string Product, string Mode, int Run, int Events, double EventsPerSecond,
    double CommitP50, double CommitP99, double BodyP50, double BodyP99, double DoneP50, double DoneP99, long RedundantBodies)
{
    public static string CsvHeader => "product,mode,run,events,events_per_s,write_p50_ms,write_p99_ms,commit_to_body_p50_ms,commit_to_body_p99_ms,commit_to_done_p50_ms,commit_to_done_p99_ms,redundant_bodies";

    public string Csv => string.Join(',', Product.Replace(',', ';'), Mode, Run, Events,
        F(EventsPerSecond), F(CommitP50), F(CommitP99), F(BodyP50), F(BodyP99), F(DoneP50), F(DoneP99), RedundantBodies);

    private static string F(double value) => double.IsNaN(value) ? "" : value.ToString("F3", CultureInfo.InvariantCulture);

    public static RunResult From(string product, string mode, int run, RunTimes times, long redundant)
    {
        var commit = new List<double>();
        var body = new List<double>();
        var done = new List<double>();
        long first = long.MaxValue, last = 0;
        for (var i = 0; i < times.Count; i++)
        {
            first = Math.Min(first, times.Start[i]);
            last = Math.Max(last, times.Body[i]);
            commit.Add(Stats.Ms(times.Committed[i] - times.Start[i]));
            body.Add(Stats.Ms(times.Body[i] - times.Committed[i]));
            if (times.Done[i] != 0)
                done.Add(Stats.Ms(times.Done[i] - times.Committed[i]));
        }

        var seconds = Stats.Ms(last - first) / 1000.0;
        var doneComplete = done.Count == times.Count;
        return new RunResult(product, mode, run, times.Count, times.Count / seconds,
            Stats.Percentile(commit, 0.50), Stats.Percentile(commit, 0.99),
            Stats.Percentile(body, 0.50), Stats.Percentile(body, 0.99),
            doneComplete ? Stats.Percentile(done, 0.50) : double.NaN, doneComplete ? Stats.Percentile(done, 0.99) : double.NaN,
            redundant);
    }
}
