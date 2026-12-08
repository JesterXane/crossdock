using System.Globalization;
using BenchmarkDotNet.Configs;
using BenchmarkDotNet.Jobs;
using BenchmarkDotNet.Running;
using BenchmarkDotNet.Toolchains.InProcess.Emit;
using Crossdock.Messaging.Competitors;
using Crossdock.Messaging.Competitors.Harness;

// MSG 9 performance round (rule 17): our outbox and inbox against Wolverine, MassTransit 8 and Brighter, same machine,
// same workload, same SQLite settings. Run by hand from the repo root, not in CI (the project is not in Crossdock.slnx):
//   dotnet run -c Release --project benchmarks/Crossdock.Messaging.Competitors -- floor [iterations] [runs]
//       hardware floor: 4 KiB write + Flush(true) latency, and the 1-row SQLite WAL synchronous=FULL commit rate.
//   dotnet run -c Release --project benchmarks/Crossdock.Messaging.Competitors -- e2e [--runs 5] [--products a,b,...]
//       [--writers 8] [--warmup 200] [--events 2000] [--rate <events/s>|auto] [--rate-events 1000] [--skips 200]
//       end to end: sustained events/s and commit-to-handled latency at saturation and at a fixed offered rate (auto:
//       half the slowest product's median saturation rate), and the duplicate-skip latency. Writes CSV and Markdown to
//       BenchmarkDotNet.Artifacts/competitors/.
//   dotnet run -c Release --project benchmarks/Crossdock.Messaging.Competitors -- overhead [BenchmarkDotNet args]
//       BenchmarkDotNet: outbox write against a plain save of the same row, per product.
//   dotnet run -c Release --project benchmarks/Crossdock.Messaging.Competitors -- pragma-scan
//       the competitors' assemblies searched for SQL that sets journal_mode or synchronous.
//   dotnet run --project benchmarks/Crossdock.Messaging.Competitors -- wolverine-codegen benchmarks/Crossdock.Messaging.Competitors
//       Wolverine's "codegen write": regenerates Internal/Generated (Wolverine 6 runs pre-generated handler code).
// Products: ours-wal, ours-delete (the app's journal mode), masstransit, wolverine, brighter, brighter-ecd10 (Brighter with
// EmptyChannelDelay 10 ms instead of its 500 ms default).
var root = Path.Combine(Path.GetTempPath(), "crossdock-competitors", Guid.NewGuid().ToString("N"));
Console.WriteLine(Floor.SqliteSettings(root));
try
{
    switch (args.FirstOrDefault())
    {
        case "floor":
            Floor.Run(root, args.Length > 1 ? Int(args[1]) : 2000, args.Length > 2 ? Int(args[2]) : 5);
            return 0;
        case "e2e":
            var rate = Option("--rate", "auto");
            return await EndToEnd.RunAsync(new EndToEndSettings(
                Option("--products", string.Join(',', ProductCatalog.Keys)).Split(','),
                Int(Option("--runs", "5")), Int(Option("--writers", "8")), Int(Option("--warmup", "200")), Int(Option("--events", "2000")),
                rate == "auto" ? null : double.Parse(rate, CultureInfo.InvariantCulture), Int(Option("--rate-events", "1000")), Int(Option("--skips", "200")),
                Path.Combine("BenchmarkDotNet.Artifacts", "competitors"), root));
        case "overhead":
            var config = ManualConfig.Create(DefaultConfig.Instance)
                .AddJob(Job.Default.WithToolchain(InProcessEmitToolchain.Instance).WithWarmupCount(3).WithIterationCount(10));
            BenchmarkRunner.Run<OverheadBenchmarks>(config, args.Skip(1).ToArray());
            return 0;
        case "wolverine-codegen":
            return await Crossdock.Messaging.Competitors.Products.WolverineProduct.CodegenAsync(args[1]);
        case "pragma-scan":
            PragmaScan.Run();
            return 0;
        default:
            Console.Error.WriteLine("usage: floor [iterations] [runs] | e2e [options] | overhead [BenchmarkDotNet args] | pragma-scan");
            return 2;
    }
}
finally
{
    try
    {
        Directory.Delete(root, recursive: true);
    }
    catch (IOException)
    {
    }
    catch (UnauthorizedAccessException)
    {
    }
}

static int Int(string value) => int.Parse(value, CultureInfo.InvariantCulture);

string Option(string name, string fallback)
{
    var at = Array.IndexOf(args, name);
    return at >= 0 && at + 1 < args.Length ? args[at + 1] : fallback;
}
