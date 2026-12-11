using System.Data.Common;
using Crossdock.Pim.Contracts;
using Crossdock.Pim.Data.Seed;
using Microsoft.EntityFrameworkCore.Diagnostics;
using Xunit.Abstractions;

namespace Crossdock.Pim.Tests;

/// <summary>
/// ARCH 2's batch lookup (decision 39): one <see cref="IItemCatalog.GetManyBySkuAsync"/> call for 200 SKUs runs the same
/// seven SQL queries as a call for one SKU, the items query and one per child table, counted by an EF Core command
/// interceptor. The 200 SKUs are the 20 seeded items and 180 SKUs that match no item.
/// </summary>
public class BatchLookupTests(ITestOutputHelper output)
{
    [Fact]
    public async Task Two_hundred_SKUs_take_one_call_and_the_same_seven_queries_as_one_SKU()
    {
        var counter = new QueryCounter();
        await using var host = await PimTestHost.StartAsync(counter);

        var seeded = PimSeed.Items.Select(i => i.Item.Sku).ToList();
        var skus = seeded.Concat(Enumerable.Range(0, 200 - seeded.Count).Select(i => $"UNKNOWN-{i:D3}")).ToList();
        Assert.Equal(200, skus.Count);

        var one = await CountAsync(host, counter, c => c.GetManyBySkuAsync([seeded[0]]));
        var many = await CountAsync(host, counter, c => c.GetManyBySkuAsync(skus));

        output.WriteLine($"1 SKU: 1 call, {one.Queries} SQL queries, {one.Batch.Items.Count} item found");
        output.WriteLine($"200 SKUs: 1 call, {many.Queries} SQL queries, {many.Batch.Items.Count} items found, {many.Batch.Missing.Count} missing");

        Assert.Equal(7, one.Queries);
        Assert.Equal(7, many.Queries);
        Assert.Equal(seeded, many.Batch.Items.Select(i => i.Sku));
        Assert.Equal(180, many.Batch.Missing.Count);
    }

    private static async Task<(int Queries, ItemBatch Batch)> CountAsync(
        PimTestHost host, QueryCounter counter, Func<IItemCatalog, Task<Kernel.Result<ItemBatch, Kernel.Error<CatalogErrorCode>>>> call)
    {
        await using var scope = host.Scope();
        var catalog = scope.Get<IItemCatalog>();
        counter.Reset();
        var result = await call(catalog);
        return (counter.Count, result.Value);
    }

    /// <summary>Counts the SQL commands that return rows.</summary>
    private sealed class QueryCounter : DbCommandInterceptor
    {
        private int _count;

        public int Count => Volatile.Read(ref _count);

        public void Reset() => Interlocked.Exchange(ref _count, 0);

        public override ValueTask<InterceptionResult<DbDataReader>> ReaderExecutingAsync(
            DbCommand command, CommandEventData eventData, InterceptionResult<DbDataReader> result, CancellationToken cancellationToken = default)
        {
            Interlocked.Increment(ref _count);
            return ValueTask.FromResult(result);
        }

        public override InterceptionResult<DbDataReader> ReaderExecuting(DbCommand command, CommandEventData eventData, InterceptionResult<DbDataReader> result)
        {
            Interlocked.Increment(ref _count);
            return result;
        }
    }
}
