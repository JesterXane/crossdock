using BenchmarkDotNet.Configs;
using BenchmarkDotNet.Jobs;
using BenchmarkDotNet.Running;
using BenchmarkDotNet.Toolchains.InProcess.Emit;
using Crossdock.Messaging.Benchmarks;

// Run by hand, not in CI:
//   dotnet run -c Release --project benchmarks/Crossdock.Messaging.Benchmarks -- --filter "*"   (throughput)
//   dotnet run -c Release --project benchmarks/Crossdock.Messaging.Benchmarks -- latency        (append p50/p99; also
//       writes BenchmarkDotNet.Artifacts/results/Crossdock.Messaging.Benchmarks.AppendLatency-report-github.md)
//   dotnet run -c Release --project benchmarks/Crossdock.Messaging.Benchmarks -- split-latency  (split command to children
//       active, p50/p99; also writes ...SplitLatency-report-github.md)
//   dotnet run -c Release --project benchmarks/Crossdock.Messaging.Benchmarks -- store-once-bytes  (bytes on disk per
//       fanned-out message, store-once against copies; also writes ...StoreOnceBytes-report-github.md)
//   dotnet run -c Release --project benchmarks/Crossdock.Messaging.Benchmarks -- groups  (consumer groups: acks/s,
//       key-parallel against partition-serial with one slow key, rebalance pause; also writes ...GroupBenchmarks-report-github.md)
//   dotnet run -c Release --project benchmarks/Crossdock.Messaging.Benchmarks -- dead-letters  (MSG 5: healthy-key
//       throughput with one poisoned key against none, dead-letter append rate, redrive throughput; also writes
//       ...DeadLetterBenchmarks-report-github.md)
//   Exchanges (MSG 3): --filter "*ExchangePublish*" "*TopicTrie*" "*FanOut*"
//   Rewind-by-time lookup against log size (MSG 6): --filter "*TimeLookup*"
//   dotnet run -c Release --project benchmarks/Crossdock.Messaging.Benchmarks -- replay  (MSG 6: replay throughput from
//       earliest, live throughput with and without a shadow; also writes ...ReplayBenchmarks-report-github.md)
//   dotnet run -c Release --project benchmarks/Crossdock.Messaging.Benchmarks -- scheduling  (MSG 7: scheduled release
//       throughput and lateness, delay-log rebuild time against the number waiting, group drain with and without lanes and
//       with and without TTL; also writes ...SchedulingBenchmarks-report-github.md)
//   dotnet run -c Release --project benchmarks/Crossdock.Messaging.Benchmarks -- request-reply  (MSG 8: round-trip
//       latency p50/p99/max and throughput for N requests at once, timeout accuracy on the real clock, codec cost; also
//       writes ...RequestReplyBenchmarks-report-github.md)
// Logs are written to temporary directories and deleted afterwards.
if (args is ["latency"])
{
    AppendLatency.Run();
    return;
}

if (args is ["split-latency"])
{
    await SplitLatency.RunAsync();
    return;
}

if (args is ["store-once-bytes"])
{
    await StoreOnceBytes.RunAsync();
    return;
}

if (args is ["groups"])
{
    await GroupBenchmarks.RunAsync();
    return;
}

if (args is ["replay"])
{
    await ReplayBenchmarks.RunAsync();
    return;
}

if (args is ["scheduling"])
{
    await SchedulingBenchmarks.RunAsync();
    return;
}

if (args is ["request-reply"])
{
    await RequestReplyBenchmarks.RunAsync();
    return;
}

if (args is ["dead-letters"])
{
    await DeadLetterBenchmarks.RunAsync();
    return;
}

var config = ManualConfig.Create(DefaultConfig.Instance)
    .AddJob(Job.ShortRun.WithToolchain(InProcessEmitToolchain.Instance));

BenchmarkSwitcher.FromAssembly(typeof(AppendBenchmarks).Assembly).Run(args, config);
