using System.Reflection;
using Crossdock.Kernel;
using Crossdock.Sample.Contracts;
using Money = Crossdock.SampleBase.Contracts.Money;
using SampleBaseContracts = Crossdock.SampleBase.Contracts;

namespace Crossdock.ContractIdl.Tests;

/// <summary>
/// Uses the golden C# that arch-idlgen generates for <c>sample.cxi</c> and <c>sample_base.cxi</c> (ARCH 7a; wiki
/// ARCH-Contract-IDL-Format): it compiles, its records and enums carry the IDL's numbers, its cache hints are
/// attributes, its constants and <c>@command</c> are generated, and its service interface can be implemented and called.
/// <c>sample.cxi</c> uses the Kernel's <c>IdempotencyKey</c>, so it compiles against <c>Crossdock.Kernel</c> (ARCH 2).
/// </summary>
public class GeneratedContractTests
{
    private static Money Money(decimal amount) => new(amount, "EUR");

    private static Item Item(int n) => new(
        Id: new Guid(n, 0, 0, new byte[8]),
        Sku: $"SKU-{n}",
        RetiredOn: null,
        Tags: ["cold"],
        StockBySite: new Dictionary<Guid, long> { [Guid.Empty] = 12 },
        Price: Money(12.50m),
        Type: ItemKind.Stock,
        Children: [],
        Ratings: [5, null],
        PricesByCode: new Dictionary<string, IReadOnlyList<Money>> { ["EUR"] = [Money(12.50m)] });

    [Fact]
    public void Record_properties_carry_their_field_numbers_in_number_order()
    {
        // In the IDL, Item declares field 2 (sku) before field 1 (id); the generated record is in number order.
        var numbers = typeof(Item).GetProperties()
            .Select(p => (p.Name, p.GetCustomAttribute<ContractFieldAttribute>()?.Number))
            .Where(p => p.Number is not null)
            .ToList();
        Assert.Equal(
            ["Id", "Sku", "RetiredOn", "Tags", "StockBySite", "Price", "Type", "Children", "Ratings", "PricesByCode"],
            numbers.Select(p => p.Name));
        Assert.Equal(Enumerable.Range(1, 10), numbers.Select(p => p.Number!.Value));
        var ctor = typeof(Item).GetConstructors().Single(c => c.GetParameters().Length == 10);
        Assert.Equal("Id", ctor.GetParameters()[0].Name);
    }

    [Fact]
    public void Every_scalar_maps_to_its_documented_dotnet_type()
    {
        var types = typeof(AllScalars).GetProperties()
            .Where(p => p.GetCustomAttribute<ContractFieldAttribute>() is not null)
            .OrderBy(p => p.GetCustomAttribute<ContractFieldAttribute>()!.Number)
            .Select(p => p.PropertyType)
            .ToList();
        Assert.Equal(
            [
                typeof(bool), typeof(sbyte), typeof(short), typeof(int), typeof(long), typeof(byte), typeof(ushort),
                typeof(uint), typeof(ulong), typeof(float), typeof(double), typeof(decimal), typeof(string),
                typeof(byte[]), typeof(Guid), typeof(DateOnly), typeof(TimeOnly), typeof(DateTimeOffset),
                typeof(TimeSpan),
            ],
            types);
    }

    [Fact]
    public void Records_compare_by_value_and_generics_close_over_their_arguments()
    {
        Assert.Equal(Money(1m), Money(1m));
        Assert.NotEqual(Money(1m), Money(2m));
        var pair = new Pair<Money, Empty>(Money(1m), new Empty());
        Assert.Equal(new Pair<Money, Empty>(Money(1m), new Empty()), pair);
        var page = new SampleBaseContracts.Page<Item>([Item(1)], NextCursor: null);
        Assert.Single(page.Items);
    }

    [Fact]
    public void Enum_values_are_the_idl_numbers()
    {
        Assert.Equal(1, (int)ItemKind.Stock);
        Assert.Equal(3, (int)ItemKind.Labor);
        Assert.False(Enum.IsDefined((ItemKind)2), "2 is reserved");
        Assert.Equal(1, (int)SampleErrorCode.NotFound);
        Assert.Equal(2, (int)SampleErrorCode.Invalid);
    }

    [Fact]
    public void Methods_carry_cache_hints_and_parameter_numbers()
    {
        var getMany = typeof(IItemStore).GetMethod(nameof(IItemStore.GetManyAsync))!;
        Assert.Equal(60, getMany.GetCustomAttribute<CacheHintAttribute>()!.MaxAgeSeconds);
        Assert.Equal(86_400, typeof(IItemStore).GetMethod(nameof(IItemStore.PingAsync))!
            .GetCustomAttribute<CacheHintAttribute>()!.MaxAgeSeconds);
        Assert.Null(typeof(IItemStore).GetMethod(nameof(IItemStore.GetAsync))!.GetCustomAttribute<CacheHintAttribute>());
        // `ref` and `class` are C# keywords, written as @ref and @class.
        var pair = typeof(IItemStore).GetMethod(nameof(IItemStore.PairAsync))!.GetParameters();
        Assert.Equal(["ref", "class", "cancellationToken"], pair.Select(p => p.Name));
        Assert.Equal([1, 2], pair.Take(2).Select(p => p.GetCustomAttribute<ContractFieldAttribute>()!.Number));
    }

    [Fact]
    public void Constants_and_commands_are_generated()
    {
        Assert.Equal(1000, SampleConstants.MaxItems);
        Assert.Equal(-40, SampleConstants.MinTemperature);
        Assert.Equal("hello \"world\"", SampleConstants.Greeting);
        Assert.True(SampleConstants.Enabled);
        Assert.Equal(100, IItemStore.DefaultLimit);
        var put = typeof(IItemStore).GetMethod(nameof(IItemStore.PutAsync))!;
        Assert.NotNull(put.GetCustomAttribute<CommandAttribute>());
        Assert.Equal(typeof(IdempotencyKey), put.GetParameters()[0].ParameterType);
        Assert.Null(typeof(IItemStore).GetMethod(nameof(IItemStore.GetAsync))!.GetCustomAttribute<CommandAttribute>());
        // Every generated type carries [GeneratedCode], so a test can tell it from a hand-written one.
        Assert.All(
            new[] { typeof(Item), typeof(ItemKind), typeof(IItemStore), typeof(SampleConstants) },
            t => Assert.Equal("arch-idlgen", t.GetCustomAttribute<System.CodeDom.Compiler.GeneratedCodeAttribute>()!.Tool));
    }

    [Fact]
    public async Task The_service_interface_can_be_implemented_and_called()
    {
        IItemStore store = new Store([Item(1), Item(2), Item(3)]);
        var found = await store.GetAsync(new Guid(2, 0, 0, new byte[8]));
        Assert.True(found.IsSuccess);
        Assert.Equal("SKU-2", found.Value.Sku);
        var missing = await store.GetAsync(Guid.NewGuid());
        Assert.Equal(SampleErrorCode.NotFound, missing.Error.Code);
        Assert.Null(await store.FindAsync("nope"));
        var first = await store.ListPageAsync(cursor: null, limit: 2);
        Assert.Equal(2, first.Value.Items.Count);
        var second = await store.ListPageAsync(first.Value.NextCursor, 2);
        Assert.Null(second.Value.NextCursor);
        Assert.Equal(Money(3.02m), (await store.PairAsync("ab", 3)).First);
        var key = new IdempotencyKey(Guid.NewGuid());
        Assert.Equal("SKU-4", (await store.PutAsync(key, Item(4))).Value.Sku);
        Assert.Equal(SampleErrorCode.Invalid, (await store.PutAsync(new IdempotencyKey(Guid.Empty), Item(4))).Error.Code);
    }

    private sealed class Store(IReadOnlyList<Item> items) : IItemStore
    {
        public Task<Result<Item, SampleError>> GetAsync(Guid id, CancellationToken cancellationToken = default) =>
            Task.FromResult(items.FirstOrDefault(i => i.Id == id) is { } item
                ? Result<Item, SampleError>.Success(item)
                : Result<Item, SampleError>.Failure(new SampleError(SampleErrorCode.NotFound, "no such item")));

        public async Task<Result<IReadOnlyList<Item>, SampleErrorCode>> GetManyAsync(
            IReadOnlyList<Guid> ids, CancellationToken cancellationToken = default)
        {
            var found = new List<Item>();
            foreach (var id in ids)
            {
                var r = await GetAsync(id, cancellationToken);
                if (r.IsFailure)
                {
                    return Result<IReadOnlyList<Item>, SampleErrorCode>.Failure(r.Error.Code);
                }

                found.Add(r.Value);
            }

            return Result<IReadOnlyList<Item>, SampleErrorCode>.Success(found);
        }

        public Task<Item?> FindAsync(string sku, CancellationToken cancellationToken = default) =>
            Task.FromResult(items.FirstOrDefault(i => i.Sku == sku));

        public Task<Result<SampleBaseContracts.Page<Item>, SampleError>> ListPageAsync(
            string? cursor, int limit, CancellationToken cancellationToken = default)
        {
            var start = cursor is null ? 0 : int.Parse(cursor, System.Globalization.CultureInfo.InvariantCulture);
            var end = Math.Min(start + limit, items.Count);
            var next = end < items.Count ? end.ToString(System.Globalization.CultureInfo.InvariantCulture) : null;
            return Task.FromResult(Result<SampleBaseContracts.Page<Item>, SampleError>.Success(new SampleBaseContracts.Page<Item>(items.Skip(start).Take(end - start).ToList(), next)));
        }

        public Task<Pair<Money, Empty>> PairAsync(string @ref, int @class, CancellationToken cancellationToken = default) =>
            Task.FromResult(new Pair<Money, Empty>(Money(@class + @ref.Length / 100m), new Empty()));

        public Task<Empty> PingAsync(CancellationToken cancellationToken = default) => Task.FromResult(new Empty());

        public Task<Result<Item, SampleError>> PutAsync(
            IdempotencyKey key, Item item, CancellationToken cancellationToken = default) =>
            Task.FromResult(key.Value == Guid.Empty
                ? Result<Item, SampleError>.Failure(new SampleError(SampleErrorCode.Invalid, "the nil key"))
                : Result<Item, SampleError>.Success(item));
    }
}
