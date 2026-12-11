using BenchmarkDotNet.Attributes;
using Crossdock.Pim.Contracts;
using Crossdock.Kernel;
using Crossdock.Pim.Catalog;
using Microsoft.Extensions.Configuration;
using Microsoft.Extensions.DependencyInjection;
using Microsoft.Extensions.Hosting;
using Microsoft.Extensions.Logging;

namespace Crossdock.Pim.Benchmarks;

/// <summary>
/// Times the catalog queries behind the PIM API against 1,000,000 items. Each operation runs in its own DI scope,
/// like one HTTP request. Set CROSSDOCK_BENCH_ITEMS to try another size.
/// </summary>
[MemoryDiagnoser]
public class CatalogBenchmarks
{
    // Seeded once per process and shared by every benchmark (the job runs in-process).
    private static readonly Lazy<BenchmarkDatabase> Database = new(() =>
    {
        var database = new BenchmarkDatabase(ItemCountFromEnvironment());
        AppDomain.CurrentDomain.ProcessExit += (_, _) => database.Dispose();
        return database;
    });

    private IHost _host = null!;
    private ItemId _middleId = new(Guid.Empty);
    private string _middleSku = "";
    private string _middleCursor = "";

    [GlobalSetup]
    public void Setup()
    {
        var database = Database.Value;
        var middle = database.ItemCount / 2;
        _middleId = new ItemId(BenchmarkDatabase.ItemId(middle));
        _middleSku = BenchmarkDatabase.Sku(middle);
        _middleCursor = ItemCursor.Encode(_middleId.Value);

        var builder = Host.CreateApplicationBuilder();
        builder.Logging.ClearProviders(); // logging every query would dominate the timings
        builder.Configuration.AddInMemoryCollection(new Dictionary<string, string?>
        {
            [$"ConnectionStrings:{PimModule.ConnectionStringName}"] = database.ConnectionString,
        });
        builder.Services.AddPimModule(builder.Configuration);
        _host = builder.Build(); // not started: the database is already migrated and seeded
    }

    [GlobalCleanup]
    public void Cleanup() => _host.Dispose();

    [Benchmark]
    public Task<Item> GetById() => Run(c => c.GetByIdAsync(_middleId), r => r.Value);

    [Benchmark]
    public Task<Item> GetBySku() => Run(c => c.GetBySkuAsync(_middleSku), r => r.Value);

    [Benchmark]
    public Task<Page<Item>> KeysetPage100() => Run(c => c.ListItemsAsync(_middleCursor, 100), r => r.Value);

    [Benchmark]
    public Task<ConversionResult> ConvertCasesToEaches() => Run(c => c.ConvertAsync(_middleId, 3, "CASE", "EA"), r => r.Value);

    private async Task<TValue> Run<TResult, TValue>(Func<IItemCatalog, Task<TResult>> call, Func<TResult, TValue> value)
    {
        await using var scope = _host.Services.CreateAsyncScope();
        var result = await call(scope.ServiceProvider.GetRequiredService<IItemCatalog>());
        return value(result);
    }

    private static int ItemCountFromEnvironment() =>
        int.TryParse(Environment.GetEnvironmentVariable("CROSSDOCK_BENCH_ITEMS"), out var count) && count > 0 ? count : 1_000_000;
}
