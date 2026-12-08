using System.Globalization;
using System.Text;
using Microsoft.Data.Sqlite;

namespace Crossdock.Messaging.Competitors.Harness;

internal sealed record EndToEndSettings(
    string[] Products, int Runs, int Writers, int Warmup, int SaturationEvents, double? Rate, int RateEvents, int Skips, string Output, string Root);

/// <summary>
/// The custom timed harness. Each run of each product is a fresh host on fresh files in a new directory under the system
/// temp directory (one disk), with a warmup of <see cref="EndToEndSettings.Warmup"/> events first. Products alternate
/// within each round, so drift on the machine is spread over all of them.
/// </summary>
internal static class EndToEnd
{
    public static async Task<int> RunAsync(EndToEndSettings settings)
    {
        Directory.CreateDirectory(settings.Output);
        var results = new List<RunResult>();
        var skips = new List<(string Product, int Run, double P50, double P99, long Redundant, string Scope)>();
        var pragmas = new SortedDictionary<string, string>(StringComparer.Ordinal);
        var names = new Dictionary<string, string>();

        for (var run = 1; run <= settings.Runs; run++)
        {
            foreach (var key in settings.Products)
            {
                var (result, skip, scope, name, skipRedundant) = await OneAsync(key, settings, run, "saturation", null, pragmas);
                names[key] = name;
                results.Add(result);
                skips.Add((name, run, Stats.Percentile(skip, 0.5), Stats.Percentile(skip, 0.99), skipRedundant, scope));
                Console.WriteLine($"  {result.Csv}  skip p50={Stats.Percentile(skip, 0.5):F3} p99={Stats.Percentile(skip, 0.99):F3}");
            }
        }

        var rate = settings.Rate ?? Math.Floor(0.5 * settings.Products.Min(k => Stats.Median(results.Where(r => r.Product == names[k]).Select(r => r.EventsPerSecond))) / 5) * 5;
        Console.WriteLine($"fixed offered rate: {rate.ToString(CultureInfo.InvariantCulture)} events/s");
        for (var run = 1; run <= settings.Runs; run++)
        {
            foreach (var key in settings.Products)
            {
                var (result, _, _, _, _) = await OneAsync(key, settings, run, "fixed", rate, pragmas);
                results.Add(result);
                Console.WriteLine($"  {result.Csv}");
            }
        }

        var stamp = DateTime.UtcNow.ToString("yyyyMMdd-HHmmss", CultureInfo.InvariantCulture);
        var csv = Path.Combine(settings.Output, $"e2e-{stamp}.csv");
        await File.WriteAllLinesAsync(csv, [RunResult.CsvHeader, .. results.Select(r => r.Csv)]);
        var skipCsv = Path.Combine(settings.Output, $"skip-{stamp}.csv");
        await File.WriteAllLinesAsync(skipCsv, ["product,run,skip_p50_ms,skip_p99_ms", .. skips.Select(s => string.Join(',', s.Product, s.Run, s.P50.ToString("F3", CultureInfo.InvariantCulture), s.P99.ToString("F3", CultureInfo.InvariantCulture)))]);
        var report = Report(settings, rate, results, skips, pragmas);
        var md = Path.Combine(settings.Output, $"e2e-{stamp}.md");
        await File.WriteAllTextAsync(md, report);
        Console.WriteLine(report);
        Console.WriteLine($"written: {csv}\n         {skipCsv}\n         {md}");
        return 0;
    }

    private static async Task<(RunResult Result, double[] Skip, string Scope, string Name, long SkipRedundant)> OneAsync(
        string key, EndToEndSettings settings, int run, string mode, double? rate, SortedDictionary<string, string> pragmas)
    {
        var directory = Path.Combine(settings.Root, $"{key}-{mode}-{run}-{Guid.NewGuid():N}");
        Directory.CreateDirectory(directory);
        var recorder = new Recorder();
        var product = ProductCatalog.Create(key, directory, recorder);
        RunResult result;
        double[] skip = [];
        long skipRedundant = 0;
        try
        {
            await product.StartAsync();
            recorder.Reset(settings.Warmup);
            await Runner.SaturationAsync(product, recorder, settings.Writers);
            await Runner.SettleAsync(recorder);

            if (mode == "saturation")
            {
                recorder.Reset(settings.SaturationEvents);
                await Runner.SaturationAsync(product, recorder, settings.Writers);
            }
            else
            {
                recorder.Reset(settings.RateEvents);
                await Runner.FixedRateAsync(product, recorder, rate!.Value);
            }

            await Runner.SettleAsync(recorder);
            var redundantBeforeSkips = recorder.RedundantBodies;
            var snapshot = recorder.Snapshot();
            if (mode == "saturation" && settings.Skips > 0)
            {
                skip = await Runner.SkipAsync(product, recorder, settings.Skips);
                await Task.Delay(500); // a duplicate that was not skipped would reach the handler body by now
            }

            result = RunResult.From(product.Name, mode == "fixed" ? $"fixed@{rate!.Value.ToString(CultureInfo.InvariantCulture)}" : $"saturation/{settings.Writers}w",
                run, snapshot, redundantBeforeSkips);
            skipRedundant = recorder.RedundantBodies - redundantBeforeSkips;
        }
        finally
        {
            await product.DisposeAsync();
        }

        SqliteConnection.ClearAllPools();
        foreach (var file in product.DatabaseFiles)
            pragmas[$"{product.Name} {Path.GetFileName(file)} (file, after run)"] = $"journal_mode={SqliteFiles.JournalOf(file)}";
        foreach (var (k, v) in PragmaReader.Seen)
            pragmas[$"{k} (EF connection, read back)"] = v;
        TryDelete(directory);
        return (result, skip, product.SkipScope, product.Name, skipRedundant);
    }

    private static void TryDelete(string directory)
    {
        try
        {
            Directory.Delete(directory, recursive: true);
        }
        catch (IOException)
        {
            // A file still held briefly by the OS; the temp root is removed at the end of the command.
        }
        catch (UnauthorizedAccessException)
        {
        }
    }

    private static string Report(EndToEndSettings settings, double rate, List<RunResult> results,
        List<(string Product, int Run, double P50, double P99, long Redundant, string Scope)> skips, SortedDictionary<string, string> pragmas)
    {
        var text = new StringBuilder();
        text.AppendLine($"# MSG 9 end to end: {settings.Runs} runs per product and mode, median (min–max) over runs");
        text.AppendLine();
        text.AppendLine($"Saturation: {settings.SaturationEvents} events, {settings.Writers} concurrent writers. Fixed rate: {settings.RateEvents} events offered at {rate.ToString(CultureInfo.InvariantCulture)}/s. Warmup {settings.Warmup} events per host.");
        text.AppendLine();
        text.AppendLine("| Product | Mode | events/s | write p50 ms | write p99 ms | commit→handler p50 ms | commit→handler p99 ms | commit→done p50 ms | commit→done p99 ms | duplicate handler runs (sum) |");
        text.AppendLine("|---|---|---|---|---|---|---|---|---|---|");
        foreach (var group in results.GroupBy(r => (r.Product, r.Mode)))
        {
            var g = group.ToList();
            text.AppendLine($"| {group.Key.Product} | {group.Key.Mode} | {Stats.Spread(g.Select(r => r.EventsPerSecond), "F1")} | {Stats.Spread(g.Select(r => r.CommitP50), "F2")} | {Stats.Spread(g.Select(r => r.CommitP99), "F2")} | {Stats.Spread(g.Select(r => r.BodyP50), "F2")} | {Stats.Spread(g.Select(r => r.BodyP99), "F2")} | {Stats.Spread(g.Select(r => r.DoneP50), "F2")} | {Stats.Spread(g.Select(r => r.DoneP99), "F2")} | {g.Sum(r => r.RedundantBodies)} |");
        }

        text.AppendLine();
        text.AppendLine($"## Duplicate skip ({settings.Skips} already-handled events delivered again, one at a time)");
        text.AppendLine();
        text.AppendLine("| Product | skip p50 ms | skip p99 ms | duplicates that reached the handler | what is timed |");
        text.AppendLine("|---|---|---|---|---|");
        foreach (var group in skips.GroupBy(s => s.Product))
            text.AppendLine($"| {group.Key} | {Stats.Spread(group.Select(s => s.P50), "F3")} | {Stats.Spread(group.Select(s => s.P99), "F3")} | {group.Sum(s => s.Redundant)} | {group.First().Scope} |");
        text.AppendLine();
        text.AppendLine("## SQLite settings read back");
        text.AppendLine();
        foreach (var (k, v) in pragmas)
            text.AppendLine($"- {k}: {v}");
        return text.ToString();
    }
}
