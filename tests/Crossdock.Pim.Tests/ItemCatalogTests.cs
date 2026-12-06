using Crossdock.Contracts.Pim;
using Crossdock.Pim.Catalog;
using Crossdock.Pim.Data.Seed;

namespace Crossdock.Pim.Tests;

public class ItemCatalogTests : IAsyncLifetime
{
    private PimTestHost _host = null!;

    public async Task InitializeAsync() => _host = await PimTestHost.StartAsync();

    public async Task DisposeAsync() => await _host.DisposeAsync();

    [Fact]
    public async Task Get_by_SKU_returns_the_item_with_every_level_in_hierarchy_order()
    {
        var item = (await Catalog(c => c.GetBySkuAsync("HK-1002"))).Value;

        Assert.Equal(PimSeed.ItemId(2), item.Id);
        Assert.Equal("EA", item.BaseUnitCode);
        Assert.Equal(["BASE", "INNER", "CASE", "PALLET"], item.PackLevels.Select(l => l.LevelRoleCode));
        Assert.Equal([1m, 6m, 24m, 3_456m], item.PackLevels.Select(l => l.BaseUnitQuantity));

        var pallet = item.PackLevels[3];
        Assert.Equal(new PalletConfigDto("CASE", 12, 12, 144), pallet.PalletConfig);
        Assert.Equal("XPX", pallet.PackageTypeCode);
        Assert.Null(pallet.Contents);
        Assert.Null(item.PackLevels[0].PackageTypeCode);
        Assert.All(item.PackLevels, l => Assert.Equal(14, l.Gtin!.Length));
        Assert.Equal(new ItemDescriptionDto("en-US", "DEFAULT", "Bamboo Cooking Spoon, 12 in"), Assert.Single(item.Descriptions));
    }

    [Fact]
    public async Task Get_by_id_matches_get_by_SKU()
    {
        var bySku = (await Catalog(c => c.GetBySkuAsync("MRO-2001"))).Value;
        var byId = (await Catalog(c => c.GetByIdAsync(bySku.Id))).Value;

        Assert.Equal(bySku.Sku, byId.Sku);
        Assert.Equal(bySku.PackLevels, byId.PackLevels);
        Assert.Equal(2, byId.Descriptions.Count);
    }

    [Fact]
    public async Task An_unknown_item_is_not_found()
    {
        Assert.Equal(CatalogErrorCode.ItemNotFound, (await Catalog(c => c.GetBySkuAsync("NOPE"))).Error.Code);
        Assert.Equal(CatalogErrorCode.ItemNotFound, (await Catalog(c => c.GetByIdAsync(Guid.CreateVersion7()))).Error.Code);
    }

    [Fact]
    public async Task Keyset_pages_return_all_20_items_once_in_Id_order()
    {
        var seen = new List<ItemDto>();
        string? cursor = null;
        var pages = 0;
        do
        {
            var page = (await Catalog(c => c.ListAsync(cursor, 7))).Value;
            seen.AddRange(page.Items);
            cursor = page.NextCursor;
            pages++;
        }
        while (cursor is not null);

        Assert.Equal(3, pages);
        Assert.Equal(PimSeed.Items.Select(i => i.Item.Id), seen.Select(i => i.Id));
    }

    [Theory]
    [InlineData(0)]
    [InlineData(1001)]
    public async Task A_limit_outside_1_to_1000_is_rejected(int limit)
    {
        Assert.Equal(CatalogErrorCode.InvalidLimit, (await Catalog(c => c.ListAsync(null, limit))).Error.Code);
    }

    [Theory]
    [InlineData("not-a-cursor")]
    [InlineData("")]
    public async Task A_malformed_cursor_is_rejected(string cursor)
    {
        Assert.Equal(CatalogErrorCode.InvalidCursor, (await Catalog(c => c.ListAsync(cursor, 10))).Error.Code);
    }

    [Fact]
    public void A_cursor_round_trips_the_last_id()
    {
        var id = Guid.CreateVersion7();

        Assert.True(ItemCursor.TryDecode(ItemCursor.Encode(id), out var decoded));
        Assert.Equal(id, decoded);
    }

    [Fact]
    public async Task Three_cases_of_a_12_pack_equal_36_each_from_the_database()
    {
        var result = (await Catalog(c => c.ConvertBySkuAsync("HK-1001", 3, "CASE", "EA"))).Value;

        Assert.Equal(36m, result.ConvertedQuantity);
        Assert.True(result.IsWholeUnits);
    }

    [Fact]
    public async Task A_pallet_converts_through_Ti_times_Hi_and_inner_packs_from_the_database()
    {
        // HK-1005: inner of 100, case of 10 inners, pallet of 18 × 10 cases.
        var result = (await Catalog(c => c.ConvertAsync(PimSeed.ItemId(5), 1, "PALLET", "INNER"))).Value;

        Assert.Equal(1_800m, result.ConvertedQuantity);
    }

    [Fact]
    public async Task Conversion_errors_are_typed()
    {
        Assert.Equal(ConversionErrorCode.UnknownUnit, (await Catalog(c => c.ConvertBySkuAsync("HK-1001", 1, "XCS", "EA"))).Error.Code);
        Assert.Equal(ConversionErrorCode.UnitNotSupportedByItem, (await Catalog(c => c.ConvertBySkuAsync("HK-1004", 1, "CASE", "EA"))).Error.Code);
        // The GS1 roles added with the containment rules are known units; no seed item has those levels.
        Assert.Equal(ConversionErrorCode.UnitNotSupportedByItem, (await Catalog(c => c.ConvertBySkuAsync("HK-1001", 1, "DISPLAY_SHIPPER", "EA"))).Error.Code);
        Assert.Equal(ConversionErrorCode.UnitNotSupportedByItem, (await Catalog(c => c.ConvertBySkuAsync("HK-1001", 1, "EA", "DISPLAY_READY_PALLET"))).Error.Code);
        Assert.Equal(ConversionErrorCode.UnitNotSupportedByItem, (await Catalog(c => c.ConvertBySkuAsync("HK-1001", 1, "TRANSPORT_LOAD", "CASE"))).Error.Code);
        Assert.Equal(ConversionErrorCode.ItemNotFound, (await Catalog(c => c.ConvertBySkuAsync("NOPE", 1, "CASE", "EA"))).Error.Code);
        Assert.Equal(ConversionErrorCode.ItemNotFound, (await Catalog(c => c.ConvertAsync(Guid.CreateVersion7(), 1, "CASE", "EA"))).Error.Code);
    }

    [Fact]
    public void A_relative_data_source_is_resolved_against_the_content_root()
    {
        var root = Path.Combine(Path.GetTempPath(), "content-root");

        var resolved = PimModule.ResolveDataSource("Data Source=crossdock.db", root);

        Assert.Contains(Path.Combine(root, "crossdock.db"), resolved);
        Assert.Equal("Data Source=:memory:", PimModule.ResolveDataSource("Data Source=:memory:", root));
    }

    private async Task<T> Catalog<T>(Func<IItemCatalog, Task<T>> call)
    {
        await using var scope = _host.Scope();
        return await call(scope.Get<IItemCatalog>());
    }
}
