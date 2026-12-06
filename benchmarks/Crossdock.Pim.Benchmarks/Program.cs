using BenchmarkDotNet.Configs;
using BenchmarkDotNet.Jobs;
using BenchmarkDotNet.Running;
using BenchmarkDotNet.Toolchains.InProcess.Emit;

// Run by hand, not in CI:
//   dotnet run -c Release --project benchmarks/Crossdock.Pim.Benchmarks
// Seeds 1,000,000 items into a temporary SQLite file once per run, then times the PIM catalog queries.
// The job runs in-process, so the seeded database is shared by every benchmark.
var config = ManualConfig.Create(DefaultConfig.Instance)
    .AddJob(Job.ShortRun.WithToolchain(InProcessEmitToolchain.Instance));

BenchmarkSwitcher.FromAssembly(typeof(Crossdock.Pim.Benchmarks.CatalogBenchmarks).Assembly).Run(args, config);
