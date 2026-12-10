using System.Diagnostics;

namespace Crossdock.CrossDb.Transport.Spike;

/// <summary>One run's latency summary, in nanoseconds, and its throughput.</summary>
public readonly record struct RunStats(double P50, double P99, double P999, double Max, double Mean, double StatementsPerSecond);

/// <summary>An estimate with its 99% confidence interval.</summary>
public readonly record struct Interval(double Point, double Low, double High);

public static class Stats
{
    /// <summary>Summarizes per-operation latencies in counter ticks (sorted in place).</summary>
    public static RunStats Summarize(long[] ticks, int count, double nsPerTick, double elapsedNs, long statements)
    {
        var span = ticks.AsSpan(0, count);
        span.Sort();
        double sum = 0;
        foreach (var t in span) sum += t;
        return new RunStats(
            Percentile(span, 0.50) * nsPerTick,
            Percentile(span, 0.99) * nsPerTick,
            Percentile(span, 0.999) * nsPerTick,
            span[^1] * nsPerTick,
            sum / count * nsPerTick,
            statements / (elapsedNs / 1e9));
    }

    /// <summary>The nearest-rank percentile of sorted values.</summary>
    public static long Percentile(ReadOnlySpan<long> sorted, double p)
    {
        var rank = (int)Math.Ceiling(p * sorted.Length) - 1;
        return sorted[Math.Clamp(rank, 0, sorted.Length - 1)];
    }

    private static double Median(Span<double> values)
    {
        values.Sort();
        var n = values.Length;
        return n % 2 == 1 ? values[n / 2] : (values[n / 2 - 1] + values[n / 2]) / 2;
    }

    /// <summary>
    /// The median across runs, with a percentile-bootstrap 99% confidence interval (Efron and Tibshirani, "An
    /// Introduction to the Bootstrap", 1993, chapter 13): resample the runs with replacement, take each resample's
    /// median, and report the 0.5th and 99.5th percentiles of those medians.
    /// </summary>
    public static Interval BootstrapMedian(IReadOnlyList<double> runs, int resamples, int seed)
    {
        var rng = new Random(seed);
        var n = runs.Count;
        var medians = new double[resamples];
        var sample = new double[n];
        for (var r = 0; r < resamples; r++)
        {
            for (var i = 0; i < n; i++) sample[i] = runs[rng.Next(n)];
            medians[r] = Median(sample);
        }
        Array.Sort(medians);
        var point = Median(runs.ToArray());
        return new Interval(point, medians[(int)(0.005 * (resamples - 1))], medians[(int)Math.Ceiling(0.995 * (resamples - 1))]);
    }

    /// <summary>
    /// Rule 18's decision rule for a lower-is-better metric: the candidate beats the baseline by at least 10% and the
    /// two 99% intervals do not overlap.
    /// </summary>
    public static (bool Wins, double Improvement) Decide(Interval baseline, Interval candidate)
    {
        var improvement = (baseline.Point - candidate.Point) / baseline.Point;
        return (improvement >= 0.10 && candidate.High < baseline.Low, improvement);
    }

    /// <summary>
    /// The counter's rate, calibrated against <see cref="Stopwatch"/> (QueryPerformanceCounter on Windows,
    /// <c>CLOCK_MONOTONIC</c> on Linux) over at least <paramref name="span"/>.
    /// </summary>
    public static double CalibrateNsPerTick(TimeSpan span)
    {
        var s0 = Stopwatch.GetTimestamp();
        var t0 = Native.Ticks();
        while (Stopwatch.GetElapsedTime(s0) < span) Thread.SpinWait(100);
        var t1 = Native.Ticks();
        var s1 = Stopwatch.GetTimestamp();
        return (s1 - s0) * 1e9 / Stopwatch.Frequency / (t1 - t0);
    }

    /// <summary>The cost of one stamp: the median of back-to-back differences, in nanoseconds.</summary>
    public static (double CounterNs, double StopwatchNs) StampCost(double nsPerTick)
    {
        const int N = 1_000_000;
        var d = new long[N];
        for (var i = 0; i < N; i++)
        {
            var a = Native.Ticks();
            var b = Native.Ticks();
            d[i] = (long)(b - a);
        }
        Array.Sort(d);
        var counter = d[N / 2] * nsPerTick;
        for (var i = 0; i < N; i++)
        {
            var a = Stopwatch.GetTimestamp();
            var b = Stopwatch.GetTimestamp();
            d[i] = b - a;
        }
        Array.Sort(d);
        return (counter, d[N / 2] * 1e9 / Stopwatch.Frequency);
    }
}
