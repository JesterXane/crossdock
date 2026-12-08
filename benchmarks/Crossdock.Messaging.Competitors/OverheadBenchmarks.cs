using BenchmarkDotNet.Attributes;
using Crossdock.Messaging.Competitors.Harness;
using Crossdock.Messaging.Competitors.Products;

namespace Crossdock.Messaging.Competitors;

/// <summary>
/// Outbox write overhead: one business write that commits one event (the product's outbox path) against the same order
/// row saved the product's plain way with no event, sequentially, with the product's dispatch and handler running as in
/// production. Ratio = outbox write / plain write of the same product.
/// </summary>
[MemoryDiagnoser]
public class OverheadBenchmarks
{
    private IProduct? _product;
    private string _directory = "";

    [Params("ours-wal", "ours-delete", "masstransit", "wolverine", "brighter")]
    public string Product { get; set; } = "";

    [GlobalSetup]
    public async Task SetupAsync()
    {
        _directory = Path.Combine(Path.GetTempPath(), "crossdock-competitors", "overhead-" + Product + "-" + Guid.NewGuid().ToString("N"));
        Directory.CreateDirectory(_directory);
        var recorder = new Recorder();
        recorder.Reset(0);
        _product = ProductCatalog.Create(Product, _directory, recorder);
        await _product.StartAsync();
    }

    [GlobalCleanup]
    public async Task CleanupAsync()
    {
        await _product!.DisposeAsync();
        try
        {
            Directory.Delete(_directory, recursive: true);
        }
        catch (IOException)
        {
        }
    }

    [Benchmark(Baseline = true)]
    public Task PlainSaveChanges() => _product!.PlainWriteAsync(Guid.CreateVersion7());

    [Benchmark]
    public Task OutboxWrite() => _product!.WriteAsync(Guid.CreateVersion7());
}
