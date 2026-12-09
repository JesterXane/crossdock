using System.Globalization;
using Crossdock.BenchFormat;
using Crossdock.TermRecord.Rendering;

namespace Crossdock.TermRecord.Charts;

/// <summary>A chart as SVG markup and as a PNG.</summary>
public sealed record ChartImage(string Title, string Svg, byte[] Png);

/// <summary>
/// CrossDB benchmark charts (DB 9, JAM-736, proof decisions 15 and 44), drawn from the result format
/// (<c>bench-result/1</c>, read by Crossdock.BenchFormat):
/// <list type="bullet">
/// <item><see cref="History"/>: one benchmark on one machine class across its stored runs, with each run's median and
/// 99% interval, the pass zone (the newest baseline median plus or minus the threshold), points coloured by verdict,
/// flagged runs ringed and accepted runs marked.</item>
/// <item><see cref="Bars"/>: every measured benchmark of one run, each bar its median with the 99% interval as a whisker
/// and, for a benchmark bounded by a hardware limit, the limit's median as a tick.</item>
/// </list>
/// </summary>
public static class BenchCharts
{
    public const int HistoryRuns = 30;

    private static readonly Theme Theme = Theme.Dark;
    private static readonly Rgb Muted = Rgb.Parse("#8b949e");
    private static readonly Rgb Grid = Rgb.Parse("#21262d");
    private static readonly Rgb Band = Rgb.Parse("#3fb950").Mix(Theme.Background, 0.82);
    private static readonly Rgb Bar = Rgb.Parse("#58a6ff");
    private static readonly Rgb LimitTick = Rgb.Parse("#e3b341");

    /// <summary>The verdict colours, in the order the legend lists them.</summary>
    private static readonly (string Verdict, Rgb Color)[] VerdictColors =
    [
        ("pass", Rgb.Parse("#3fb950")),
        ("watch", Rgb.Parse("#d29922")),
        ("regression", Rgb.Parse("#ff7b72")),
        ("faster", Rgb.Parse("#58a6ff")),
        ("no-baseline", Muted),
        ("noisy", Rgb.Parse("#bc8cff")),
    ];

    /// <summary>The runs and accepts ledger of one class directory of a results tree (the bench-results branch).</summary>
    public static (List<RunFile> Runs, Accepts Accepts) LoadClass(string classDirectory)
    {
        var runs = new List<RunFile>();
        var accepts = Accepts.Empty;
        foreach (var path in Directory.EnumerateFiles(classDirectory, "*.txt"))
        {
            var bytes = File.ReadAllBytes(path);
            try
            {
                if (Path.GetFileName(path) == "accepts.txt")
                    accepts = Accepts.Parse(bytes);
                else
                    runs.Add(RunFile.Parse(bytes));
            }
            catch (BenchFormatException e)
            {
                throw new InvalidDataException($"{path}: {e.Message}", e);
            }
        }
        return (Order(runs), accepts);
    }

    /// <summary>Runs oldest first, as the Rust comparison orders them: by start time, then ID.</summary>
    public static List<RunFile> Order(IEnumerable<RunFile> runs) =>
        runs.OrderBy(r => r.Run.UnixS).ThenBy(r => r.Run.Id, StringComparer.Ordinal).ToList();

    public static ChartImage History(IReadOnlyList<RunFile> classRuns, Accepts accepts, string bench, int last = HistoryRuns)
    {
        var runs = Order(classRuns).Where(r => r.Bench(bench) is { MedianNs: not null }).TakeLast(last).ToList();
        if (runs.Count == 0)
            throw new ArgumentException($"no stored run measured {bench}");
        var cls = runs[^1].Machine.Class;
        var title = $"{bench} on {cls}";
        var newest = runs.LastOrDefault(r => r.Verdicts.Any(v => v.Name == bench && v.BaselineMedianNs is not null));
        var bandVerdict = newest?.Verdicts.First(v => v.Name == bench);
        return Draw(960, 540, title, canvas => DrawHistory(canvas, title, runs, accepts, bench, bandVerdict));
    }

    public static ChartImage Bars(RunFile run, string? suite = null)
    {
        var benches = run.Benches
            .Where(b => b.MedianNs is not null && (suite is null || b.Name.StartsWith(suite + "/", StringComparison.Ordinal)))
            .ToList();
        if (benches.Count == 0)
            throw new ArgumentException(suite is null ? "the run measured no benchmark" : $"the run measured nothing in suite {suite}");
        var title = $"{suite ?? "all suites"}, run {run.Run.Id} on {run.Machine.Class}";
        return Draw(1100, 96 + benches.Count * 28 + 36, title, canvas => DrawBars(canvas, title, run, benches));
    }

    private static ChartImage Draw(int width, int height, string title, Action<ICanvas> draw)
    {
        var svg = new SvgCanvas(width, height, title, Theme.Background);
        draw(svg);
        var raster = new RasterCanvas(new Raster(width, height, Theme.Background), GlyphSources.Default);
        draw(raster);
        return new ChartImage(title, svg.ToString(), PngEncoder.Encode(raster.Raster));
    }

    private static void DrawHistory(
        ICanvas c, string title, List<RunFile> runs, Accepts accepts, string bench, VerdictRecord? band)
    {
        const double left = 104, right = 936, top = 72, bottom = 440;
        c.Text(24, 16, Fit(title, 100), Theme.Foreground);
        var bandText = band is null
            ? "no pass zone yet: fewer than 3 accepted runs"
            : $"pass zone: baseline median {Ns(band.BaselineMedianNs!.Value)} ± {band.Threshold * 100:0.#}%";
        c.Text(24, 40, $"median time per operation, 99% interval; {bandText}", Muted);

        var values = runs.SelectMany(r =>
        {
            var b = r.Bench(bench)!;
            return new[] { b.MedianNs!.Value, b.MedianLow ?? b.MedianNs.Value, b.MedianHigh ?? b.MedianNs.Value };
        }).ToList();
        if (band is not null)
        {
            values.Add(band.BaselineMedianNs!.Value * (1 - band.Threshold));
            values.Add(band.BaselineMedianNs.Value * (1 + band.Threshold));
        }
        var (lo, hi) = Range(values);
        double Y(double v) => bottom - (v - lo) / (hi - lo) * (bottom - top);

        for (var i = 0; i <= 4; i++)
        {
            var v = lo + (hi - lo) * i / 4;
            c.Rect(left, Math.Round(Y(v)), right - left, 1, Grid);
            c.Text(left - 8, Y(v) - 9, Ns(v), Muted, Anchor.End);
        }
        if (band is not null)
        {
            var (bLo, bHi) = (Y(band.BaselineMedianNs!.Value * (1 + band.Threshold)), Y(band.BaselineMedianNs.Value * (1 - band.Threshold)));
            c.Rect(left, bLo, right - left, bHi - bLo, Band);
        }
        c.Rect(left, top, 1, bottom - top, Theme.Border);
        c.Rect(left, bottom, right - left, 1, Theme.Border);

        var step = (right - left) / runs.Count;
        double X(int i) => left + (i + 0.5) * step;
        var labelEvery = Math.Max(1, (int)Math.Ceiling(runs.Count / 10.0));
        var oneDay = runs.Select(r => Utc(r).Date).Distinct().Count() == 1;
        for (var i = 0; i < runs.Count; i++)
        {
            var b = runs[i].Bench(bench)!;
            if (i > 0)
                c.Line(X(i - 1), Y(runs[i - 1].Bench(bench)!.MedianNs!.Value), X(i), Y(b.MedianNs!.Value), Theme.Border);
            if (i % labelEvery == 0 || i == runs.Count - 1)
                c.Text(X(i), bottom + 8, RunLabel(runs[i], oneDay), Muted, Anchor.Middle);
        }
        for (var i = 0; i < runs.Count; i++)
        {
            var b = runs[i].Bench(bench)!;
            var x = X(i);
            if (b.MedianLow is { } low && b.MedianHigh is { } high)
            {
                c.Rect(x, Y(high), 1, Y(low) - Y(high) + 1, Theme.Foreground);
                c.Rect(x - 3, Y(high), 7, 1, Theme.Foreground);
                c.Rect(x - 3, Y(low), 7, 1, Theme.Foreground);
            }
            var verdict = runs[i].Verdicts.FirstOrDefault(v => v.Name == bench)?.Result;
            var noisy = runs[i].Run.Noisy is not null;
            c.Disc(x, Y(b.MedianNs!.Value), 4.5, ColorOf(verdict ?? (noisy ? "noisy" : null)));
            if (verdict == "regression")
                c.Ring(x, Y(b.MedianNs.Value), 9, ColorOf("regression"));
            if (accepts.Decision(runs[i].Run.Id, bench) == Accepts.Accepted)
                c.Text(x, Y(b.MedianNs.Value) - 32, "A", Theme.Foreground, Anchor.Middle);
        }

        // Legend.
        var lx = 24.0;
        foreach (var (name, color) in VerdictColors)
        {
            c.Disc(lx + 5, 500, 4.5, color);
            c.Text(lx + 16, 491, name, Muted);
            lx += 16 + (name.Length + 3) * ICanvas.CharWidth;
        }
        c.Ring(lx + 5, 500, 9, ColorOf("regression"));
        c.Text(lx + 20, 491, "flagged", Muted);
        lx += 20 + 10 * ICanvas.CharWidth;
        c.Text(lx, 491, "A accepted", Theme.Foreground);
        c.Text(936, 491, $"{runs.Count} runs", Muted, Anchor.End);
    }

    private static void DrawBars(ICanvas c, string title, RunFile run, List<BenchRecord> benches)
    {
        const double nameX = 24, barLeft = 520, barRight = 860, valueX = 872;
        c.Text(24, 16, Fit(title, 118), Theme.Foreground);
        c.Text(24, 40, "median time per operation, 99% interval; ticks: the bounding hardware limit's median", Muted);
        var y = 80.0;
        foreach (var b in benches)
        {
            var suite = b.Name[..(b.Name.IndexOf('/') + 1)];
            var limit = b.BoundedBy is null ? null : run.Bench(suite + b.BoundedBy);
            var max = new[] { b.MedianHigh ?? b.MedianNs!.Value, b.MedianNs!.Value, limit?.MedianNs ?? 0 }.Max() * 1.1;
            double X(double v) => barLeft + v / max * (barRight - barLeft);
            c.Text(nameX, y, Fit(b.Name + (b.Role == "limit" ? " (limit)" : ""), 54), b.Role == "limit" ? LimitTick : Theme.Foreground);
            c.Rect(barLeft, y + 3, X(b.MedianNs.Value) - barLeft, 12, b.Role == "limit" ? LimitTick.Mix(Theme.Background, 0.4) : Bar);
            if (b.MedianLow is { } low && b.MedianHigh is { } high)
            {
                c.Rect(X(low), y + 8, X(high) - X(low) + 1, 1, Theme.Foreground);
                c.Rect(X(low), y + 4, 1, 9, Theme.Foreground);
                c.Rect(X(high), y + 4, 1, 9, Theme.Foreground);
            }
            var text = Ns(b.MedianNs.Value);
            if (limit?.MedianNs is { } l)
            {
                c.Rect(X(l), y, 2, 18, LimitTick);
                text += string.Create(CultureInfo.InvariantCulture, $" ({b.MedianNs.Value / l:0.00}x limit)");
            }
            c.Text(valueX, y, text, Muted);
            y += 28;
        }
    }

    private static Rgb ColorOf(string? verdict)
    {
        foreach (var (name, color) in VerdictColors)
        {
            if (name == verdict)
                return color;
        }
        return Theme.Foreground;
    }

    /// <summary>A run's start in UTC, from its <c>unix_s</c>, which every run records.</summary>
    private static DateTime Utc(RunFile r) => DateTime.UnixEpoch.AddSeconds(r.Run.UnixS);

    /// <summary>A label for a run on the x axis, in UTC: its month and day, or its time of day when all the charted
    /// runs fall on one day.</summary>
    private static string RunLabel(RunFile r, bool oneDay) =>
        Utc(r).ToString(oneDay ? "HH:mm:ss" : "MM-dd", System.Globalization.CultureInfo.InvariantCulture);

    private static (double Lo, double Hi) Range(List<double> values)
    {
        var (lo, hi) = (values.Min(), values.Max());
        var pad = hi > lo ? (hi - lo) * 0.08 : Math.Max(Math.Abs(hi) * 0.05, 1e-9);
        return (Math.Max(0, lo - pad), hi + pad);
    }

    /// <summary>A duration in nanoseconds with 3 significant digits and a unit (ns, µs, ms, s).</summary>
    internal static string Ns(double ns)
    {
        var (value, unit) = Math.Abs(ns) switch
        {
            < 1e3 => (ns, "ns"),
            < 1e6 => (ns / 1e3, "µs"),
            < 1e9 => (ns / 1e6, "ms"),
            _ => (ns / 1e9, "s"),
        };
        var digits = Math.Abs(value) >= 100 ? 0 : Math.Abs(value) >= 10 ? 1 : 2;
        return value.ToString("F" + digits, CultureInfo.InvariantCulture) + " " + unit;
    }

    private static string Fit(string s, int chars) => s.Length <= chars ? s : s[..(chars - 1)] + "…";
}
