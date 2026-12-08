using BenchmarkDotNet.Attributes;
using BenchmarkDotNet.Columns;
using BenchmarkDotNet.Configs;
using BenchmarkDotNet.Jobs;
using BenchmarkDotNet.Toolchains.InProcess.Emit;

namespace Crossdock.Messaging.Benchmarks;

/// <summary>
/// The MSG 9 BenchmarkDotNet job: in process, 3 warmup and 10 measured iterations (each iteration a run of many
/// operations), with the median, minimum and maximum of the iterations.
/// </summary>
public sealed class OutboxBenchmarkConfig : ManualConfig
{
    public OutboxBenchmarkConfig()
    {
        AddJob(Job.Default.WithToolchain(InProcessEmitToolchain.Instance).WithWarmupCount(3).WithIterationCount(10).WithId("MSG9"));
        AddColumn(StatisticColumn.Median, StatisticColumn.Min, StatisticColumn.Max);
    }
}

/// <summary>
/// Outbox write overhead (MSG 9): one order row plus its event in one SaveChanges (OutboxWriter.AddAsync, then the
/// commit), against the same order row in a plain SaveChanges, one at a time, in each journal mode at synchronous=FULL.
/// The dispatcher and the handler run as in the app, so the outbox write shares the producer file with the dispatcher's
/// deletes. Ratio = outbox write / plain SaveChanges.
/// </summary>
[Config(typeof(OutboxBenchmarkConfig))]
[MemoryDiagnoser]
public class OutboxWriteBenchmarks
{
    private OutboxFixture? _fixture;

    [Params(OutboxJournal.Wal, OutboxJournal.Delete)]
    public OutboxJournal Journal { get; set; }

    [GlobalSetup]
    public async Task SetupAsync() => _fixture = await OutboxFixture.StartAsync(Journal);

    [GlobalCleanup]
    public async Task CleanupAsync() => await _fixture!.DisposeAsync();

    [Benchmark(Baseline = true)]
    public Task PlainSaveChanges() => _fixture!.PlainWriteAsync(Guid.CreateVersion7());

    [Benchmark]
    public Task OutboxWrite() => _fixture!.WriteAsync(Guid.CreateVersion7());
}

/// <summary>
/// Duplicate-skip cost (MSG 9): an event the handler already handled is published again with the same message id; the
/// operation ends when the handler's runner has found its inbox row, committed and acked (IEventingProbe.DuplicateSkipped).
/// It covers the broker publish, the queue delivery and poll, the inbox lookup, the commit and the ack.
/// </summary>
[Config(typeof(OutboxBenchmarkConfig))]
[MemoryDiagnoser]
public class OutboxDuplicateSkipBenchmarks
{
    private const int Handled = 200;
    private OutboxFixture? _fixture;
    private int _next;

    [Params(OutboxJournal.Wal, OutboxJournal.Delete)]
    public OutboxJournal Journal { get; set; }

    [GlobalSetup]
    public async Task SetupAsync()
    {
        _fixture = await OutboxFixture.StartAsync(Journal);
        _fixture.Recorder.Reset(Handled);
        foreach (var id in _fixture.Recorder.Ids)
            await _fixture.WriteAsync(id);
        await _fixture.Recorder.AllHandled.WaitAsync(TimeSpan.FromMinutes(2));
    }

    [GlobalCleanup]
    public async Task CleanupAsync() => await _fixture!.DisposeAsync();

    [Benchmark]
    public Task DuplicateSkip() => _fixture!.RedeliverAsync(_fixture.Recorder.Ids[_next++ % Handled]);
}
