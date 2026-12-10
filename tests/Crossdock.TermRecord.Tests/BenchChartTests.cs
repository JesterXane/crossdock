using System.Buffers.Binary;
using System.Text;
using Crossdock.BenchFormat;
using Crossdock.TermRecord.Charts;

namespace Crossdock.TermRecord.Tests;

/// <summary>The CrossDB benchmark charts (DB 9, decisions 15 and 44), drawn from run files made by editing the Rust
/// writer's golden file.</summary>
public class BenchChartTests
{
    private static string GoldenRun()
    {
        var dir = new DirectoryInfo(AppContext.BaseDirectory);
        while (dir is not null && !File.Exists(Path.Combine(dir.FullName, "Crossdock.slnx")))
            dir = dir.Parent;
        return Encoding.UTF8.GetString(File.ReadAllBytes(Path.Combine(dir!.FullName,
            "crossdb", "testing", "crossdb-bench-format", "golden", "bench-result", "v1", "full.txt")));
    }

    /// <summary>The golden run as run <paramref name="n"/> of a class: its own ID, start time, date, median and
    /// verdict for demo/a.</summary>
    private static string Run(int n, double median, string verdict)
    {
        var id = $"2026-12-{n:00}T03-17-00Z-0123456789ab";
        return GoldenRun()
            .Replace("id=2026-12-09T03-17-00Z-0123456789ab", $"id={id}", StringComparison.Ordinal)
            .Replace("date=2026-12-09T03:17:00Z", $"date=2026-12-{n:00}T03:17:00Z", StringComparison.Ordinal)
            .Replace("unix_s=1796786220", $"unix_s={1796786220 + (n - 9) * 86400}", StringComparison.Ordinal)
            .Replace("median_ns=46.25 ", $"median_ns={median} ", StringComparison.Ordinal)
            .Replace("verdict name=demo/a result=pass", $"verdict name=demo/a result={verdict}", StringComparison.Ordinal);
    }

    private static List<RunFile> Runs() =>
    [
        RunFile.Parse(Run(3, 46.0, "no-baseline")),
        RunFile.Parse(Run(1, 46.5, "no-baseline")),
        RunFile.Parse(Run(2, 46.2, "pass")),
        RunFile.Parse(Run(4, 52.0, "regression")),
    ];

    private static (int Width, int Height) PngSize(byte[] png)
    {
        Assert.Equal([0x89, (byte)'P', (byte)'N', (byte)'G'], png[..4]);
        return (BinaryPrimitives.ReadInt32BigEndian(png.AsSpan(16)), BinaryPrimitives.ReadInt32BigEndian(png.AsSpan(20)));
    }

    [Fact]
    public void The_history_orders_runs_draws_the_pass_zone_rings_the_flagged_run_and_marks_the_accepted_one()
    {
        var accepts = Accepts.Empty.Append(new Accept("2026-12-02T03-17-00Z-0123456789ab", "demo/a", "JAM-950", Accepts.Accepted));
        var chart = BenchCharts.History(Runs(), accepts, "demo/a");

        Assert.Equal((960, 540), PngSize(chart.Png));
        Assert.Equal("demo/a on linux-x86_64-4c8t-16g-0a1b2c3d", chart.Title);
        // Oldest first, labelled by month and day.
        var labels = new[] { ">12-01<", ">12-02<", ">12-03<", ">12-04<" }.Select(l => chart.Svg.IndexOf(l, StringComparison.Ordinal)).ToList();
        Assert.All(labels, i => Assert.True(i > 0));
        Assert.Equal(labels.Order(), labels);
        // The band is the newest baseline: 46.1 ns, 5%.
        Assert.Contains("pass zone: baseline median 46.1 ns ± 5%", chart.Svg);
        // One ring (the regression), one accepted mark.
        Assert.Equal(2, Count(chart.Svg, "fill=\"none\" stroke=\"#ff7b72\"")); // the run's ring and the legend's
        Assert.Contains(">A<", chart.Svg);
        Assert.Contains(">4 runs<", chart.Svg);
    }

    [Fact]
    public void Runs_on_one_day_are_labelled_by_their_UTC_time()
    {
        string Second(int s) => GoldenRun().Replace("unix_s=1796786220", $"unix_s={1796786220 + s}", StringComparison.Ordinal)
            .Replace("id=2026-12-09T03-17-00Z-0123456789ab", $"id=local-{s}", StringComparison.Ordinal);
        var chart = BenchCharts.History([RunFile.Parse(Second(0)), RunFile.Parse(Second(20))], Accepts.Empty, "demo/a");
        Assert.Contains(">03:17:00<", chart.Svg);
        Assert.Contains(">03:17:20<", chart.Svg);
    }

    [Fact]
    public void The_history_keeps_the_last_runs_and_refuses_a_benchmark_never_measured()
    {
        var chart = BenchCharts.History(Runs(), Accepts.Empty, "demo/a", last: 2);
        Assert.Contains(">2 runs<", chart.Svg);
        Assert.DoesNotContain(">12-01<", chart.Svg);
        Assert.Throws<ArgumentException>(() => BenchCharts.History(Runs(), Accepts.Empty, "demo/b c"));
    }

    [Fact]
    public void The_bars_show_each_measured_benchmark_and_its_ratio_to_its_limit()
    {
        // Make demo/b c measured and bounded by demo/a.
        var text = Run(4, 46.25, "pass")
            .Replace("median_ns=none median_low=none median_high=none median_coverage=none", "median_ns=92.5 median_low=92 median_high=93 median_coverage=0.75", StringComparison.Ordinal)
            .Replace("refused=\"operation takes 3.0 ns, below the \\\"latency floor\\\"\"", "refused=none", StringComparison.Ordinal)
            .Replace("samples name=\"demo/b c\" values=none", "samples name=\"demo/b c\" values=92,92.5,93", StringComparison.Ordinal);
        var run = RunFile.Parse(text);
        Assert.Equal(92.5, run.Bench("demo/b c")!.MedianNs);

        var chart = BenchCharts.Bars(run, "demo");
        Assert.Equal((1100, 96 + 2 * 28 + 36), PngSize(chart.Png));
        Assert.Contains(">demo/a (limit)<", chart.Svg);
        Assert.Contains(">92.5 ns (2.00x limit)<", chart.Svg);
        Assert.Throws<ArgumentException>(() => BenchCharts.Bars(run, "other"));
    }

    [Theory]
    [InlineData(1.734, "1.73 ns")]
    [InlineData(46.25, "46.2 ns")]
    [InlineData(354.9, "355 ns")]
    [InlineData(7180, "7.18 µs")]
    [InlineData(79177.36, "79.2 µs")]
    [InlineData(2.5e9, "2.50 s")]
    public void Durations_have_three_significant_digits_and_a_unit(double ns, string text) =>
        Assert.Equal(text, BenchCharts.Ns(ns));

    [Fact]
    public async Task The_chart_command_reads_a_results_tree_and_writes_both_files()
    {
        var root = Path.Combine(Path.GetTempPath(), $"termrecord-charts-{Guid.NewGuid():N}");
        var cls = Path.Combine(root, "linux-x86_64-4c8t-16g-0a1b2c3d");
        Directory.CreateDirectory(cls);
        try
        {
            foreach (var (n, m, v) in new[] { (1, 46.5, "no-baseline"), (2, 46.2, "pass") })
                await File.WriteAllBytesAsync(Path.Combine(cls, $"run{n}.txt"), Encoding.UTF8.GetBytes(Run(n, m, v)));
            await File.WriteAllBytesAsync(Path.Combine(cls, "accepts.txt"), Encoding.UTF8.GetBytes(Accepts.Header + "\n"));
            var output = new StringWriter();
            var error = new StringWriter();
            var outPath = Path.Combine(root, "out", "history");

            var code = await ChartCommand.RunAsync(
                ["history", "--results", root, "--class", "linux-x86_64-4c8t-16g-0a1b2c3d", "--bench", "demo/a", "--out", outPath], output, error);

            Assert.Equal(0, code);
            Assert.StartsWith("<svg ", await File.ReadAllTextAsync(outPath + ".svg"));
            Assert.Equal((960, 540), PngSize(await File.ReadAllBytesAsync(outPath + ".png")));
            Assert.Equal(2, await ChartCommand.RunAsync(["history", "--bogus", "x", "--out", outPath], output, error));
            await File.WriteAllTextAsync(Path.Combine(cls, "bad.txt"), "crossdb-bench-result 1\nrun x=1\n");
            Assert.Equal(1, await ChartCommand.RunAsync(
                ["history", "--results", root, "--class", "linux-x86_64-4c8t-16g-0a1b2c3d", "--bench", "demo/a", "--out", outPath], output, error));
            Assert.Contains("bad.txt", error.ToString());
        }
        finally
        {
            Directory.Delete(root, recursive: true);
        }
    }

    private static int Count(string text, string part)
    {
        var n = 0;
        for (var i = text.IndexOf(part, StringComparison.Ordinal); i >= 0; i = text.IndexOf(part, i + 1, StringComparison.Ordinal))
            n++;
        return n;
    }
}
