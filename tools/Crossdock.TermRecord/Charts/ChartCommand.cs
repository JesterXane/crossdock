using System.Globalization;
using System.Text;
using Crossdock.BenchFormat;

namespace Crossdock.TermRecord.Charts;

/// <summary>The <c>chart</c> command (see Program.cs's usage): parses its options, draws, writes the two files.</summary>
internal static class ChartCommand
{
    public static async Task<int> RunAsync(string[] args, TextWriter output, TextWriter error)
    {
        if (args.Length == 0 || args[0] is not ("history" or "bars" or "values"))
        {
            error.WriteLine("usage: chart history --results <tree> --class <class> --bench <suite/name> --out <path> [--last 30] | chart bars --run <file> [--suite <name>] --out <path> | chart values --in <tsv> --unit <unit> [--title <text>] --out <path> | chart csv --out <path> --csv <file> --unit <text> --group <name> [...]");
            return 2;
        }

        var options = new Dictionary<string, string>();
        for (var i = 1; i < args.Length; i++)
        {
            if (!args[i].StartsWith("--", StringComparison.Ordinal) || i + 1 >= args.Length)
            {
                error.WriteLine($"expected --option value, found '{args[i]}'");
                return 2;
            }
            options[args[i][2..]] = args[++i];
        }

        string Required(string name) =>
            options.TryGetValue(name, out var v) ? v : throw new ArgumentException($"--{name} is required.");

        ChartImage chart;
        string outPath;
        try
        {
            outPath = Required("out");
            if (args[0] == "history")
            {
                var allowed = new[] { "results", "class", "bench", "out", "last" };
                if (options.Keys.FirstOrDefault(k => !allowed.Contains(k)) is { } unknown)
                    throw new ArgumentException($"Unknown option '--{unknown}'.");
                var last = BenchCharts.HistoryRuns;
                if (options.TryGetValue("last", out var l) &&
                    (!int.TryParse(l, NumberStyles.None, CultureInfo.InvariantCulture, out last) || last < 1))
                    throw new ArgumentException($"--last must be a whole number of at least 1; it is '{l}'.");
                var (runs, accepts) = BenchCharts.LoadClass(Path.Combine(Required("results"), Required("class")));
                chart = BenchCharts.History(runs, accepts, Required("bench"), last);
            }
            else if (args[0] == "values")
            {
                var allowed = new[] { "in", "unit", "title", "out" };
                if (options.Keys.FirstOrDefault(k => !allowed.Contains(k)) is { } unknown)
                    throw new ArgumentException($"Unknown option '--{unknown}'.");
                var input = Required("in");
                var values = ValuesChart.Parse(await File.ReadAllTextAsync(input));
                chart = ValuesChart.Draw(values, Required("unit"), options.GetValueOrDefault("title") ?? Path.GetFileName(input));
            }
            else
            {
                var allowed = new[] { "run", "suite", "out" };
                if (options.Keys.FirstOrDefault(k => !allowed.Contains(k)) is { } unknown)
                    throw new ArgumentException($"Unknown option '--{unknown}'.");
                var run = RunFile.Parse(await File.ReadAllBytesAsync(Required("run")));
                chart = BenchCharts.Bars(run, options.GetValueOrDefault("suite"));
            }
        }
        catch (Exception e) when (e is ArgumentException or BenchFormatException or InvalidDataException or IOException)
        {
            error.WriteLine(e.Message);
            return e is ArgumentException ? 2 : 1;
        }

        Directory.CreateDirectory(Path.GetDirectoryName(Path.GetFullPath(outPath))!);
        await File.WriteAllTextAsync(outPath + ".svg", chart.Svg, new UTF8Encoding(false));
        await File.WriteAllBytesAsync(outPath + ".png", chart.Png);
        output.WriteLine($"{outPath}.svg, {outPath}.png: {chart.Title}");
        return 0;
    }
}
