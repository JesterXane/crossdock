// Round trips of every Kernel type and every PIM contract type through their generated C# wire packages
// (Crossdock.Kernel.Wire, Crossdock.Pim.Contracts.Wire), in cxw and in the JSON debug mapping (ARCH 7, JAM-674, Done
// when: "a round-trip test covers every Kernel type and every contract"). The golden sample.cxi covers every IDL type
// (tests/Crossdock.Rpc.Tests); this covers the real contracts. The Rust twin is arch/demos/arch-rpc-demo/tests/contracts.rs.
//
// The records hold IReadOnlyList fields, which C# record equality compares by reference, so a value read back is
// checked by writing it again: the same cxw bytes and the same canonical JSON text, plus the fields a list can hide.

using System.Text;
using Crossdock.Kernel;
using Crossdock.Kernel.Wire;
using Crossdock.Pim.Contracts;
using Crossdock.Pim.Contracts.Wire;
using Crossdock.Rpc;
using Crossdock.Rpc.Demo;

namespace Crossdock.Rpc.Demo.Tests;

public sealed class ContractRoundTripTests
{
    private static T RoundTrip<T>(IRecordCodec<T> codec, T v)
    {
        var bytes = WireCodec.Encode(codec, v);
        var back = WireCodec.Decode(codec, bytes);
        Assert.Equal(bytes, WireCodec.Encode(codec, back));

        var json = WireCodec.EncodeJson(codec, v);
        var fromJson = WireCodec.DecodeJson(codec, Encoding.UTF8.GetBytes(json));
        Assert.Equal(json, WireCodec.EncodeJson(codec, fromJson));
        Assert.Equal(bytes, WireCodec.Encode(codec, fromJson));
        return back;
    }

    private static readonly ItemId Id = new(DemoCatalog.ItemGuid);

    private static PackLevel Level(string role, bool full) => new(
        role,
        full ? "BOX" : null,
        full ? "10012345678902" : null,
        full ? new PackLevelContents("BASE", 12.000000m) : null,
        full ? new PalletConfig("CASE", 10, 5, 50) : null,
        12.000000m,
        new Dimensions(12.500000m, 8.000000m, 4.250000m, "IN"),
        new Weight(3.500000m, 3.000000m, "LB"));

    private static readonly Item FullItem = new(
        Id,
        "WIDGET-12",
        "EA",
        [new ItemDescription("en-US", "WEB", "Steel widget, 12 per case"), new ItemDescription("de-DE", "WEB", "Stahl-Widget, 12 pro Karton \U0001F4E6")],
        [Level("BASE", false), Level("CASE", true)]);

    [Theory]
    [InlineData("1.5000")]
    [InlineData("-0.0001")]
    [InlineData("999999999999999999999999.9999")]
    [InlineData("-999999999999999999999999.9999")]
    public void Money_round_trips(string amount)
    {
        var v = new Money(decimal.Parse(amount, System.Globalization.CultureInfo.InvariantCulture), "EUR");
        Assert.Equal(v, RoundTrip(MoneyCodec.Instance, v));
    }

    [Theory]
    [InlineData("0.000000")]
    [InlineData("12.000000")]
    [InlineData("9999999999999999999999.999999")]
    public void Quantity_round_trips(string value)
    {
        var v = new Quantity(decimal.Parse(value, System.Globalization.CultureInfo.InvariantCulture), "KGM");
        Assert.Equal(v, RoundTrip(QuantityCodec.Instance, v));
    }

    [Fact]
    public void IdempotencyKey_Error_and_Page_round_trip()
    {
        var key = new IdempotencyKey(Guid.Parse("0192f8a0-7b1c-7cc3-9a4e-2f1d3c5b6a70"));
        Assert.Equal(key, RoundTrip(IdempotencyKeyCodec.Instance, key));

        var catalogError = new ErrorCodec<CatalogErrorCode>(new PlainArg<CatalogErrorCode>(CatalogErrorCodeCodec.Instance));
        foreach (var code in Enum.GetValues<CatalogErrorCode>())
        {
            var e = new Error<CatalogErrorCode>(code, "m");
            Assert.Equal(e, RoundTrip(catalogError, e));
        }

        var conversionError = new ErrorCodec<ConversionErrorCode>(new PlainArg<ConversionErrorCode>(ConversionErrorCodeCodec.Instance));
        foreach (var code in Enum.GetValues<ConversionErrorCode>())
        {
            var e = new Error<ConversionErrorCode>(code, "m");
            Assert.Equal(e, RoundTrip(conversionError, e));
        }

        var pages = new PageCodec<Item>(new PlainArg<Item>(new Rec<Item>(ItemCodec.Instance)));
        var page = RoundTrip(pages, new Page<Item>([FullItem, FullItem], "next"));
        Assert.Equal(2, page.Items.Count);
        Assert.Equal("next", page.NextCursor);
        var last = RoundTrip(pages, new Page<Item>([], null));
        Assert.Empty(last.Items);
        Assert.Null(last.NextCursor);
    }

    [Fact]
    public void Every_PIM_record_round_trips()
    {
        Assert.Equal(Id, RoundTrip(ItemIdCodec.Instance, Id));
        var item = RoundTrip(ItemCodec.Instance, FullItem);
        Assert.Equal(FullItem.Descriptions, item.Descriptions);
        Assert.Equal(FullItem.PackLevels, item.PackLevels);
        Assert.Equal(FullItem.Descriptions[1], RoundTrip(ItemDescriptionCodec.Instance, FullItem.Descriptions[1]));
        var full = Level("CASE", true);
        Assert.Equal(full, RoundTrip(PackLevelCodec.Instance, full));
        Assert.Equal(Level("BASE", false), RoundTrip(PackLevelCodec.Instance, Level("BASE", false)));
        Assert.Equal(full.Contents, RoundTrip(PackLevelContentsCodec.Instance, full.Contents!));
        Assert.Equal(full.PalletConfig, RoundTrip(PalletConfigCodec.Instance, full.PalletConfig!));
        Assert.Equal(full.Dimensions, RoundTrip(DimensionsCodec.Instance, full.Dimensions));
        Assert.Equal(full.Weight, RoundTrip(WeightCodec.Instance, full.Weight));
        var conversion = new ConversionResult(Id, "WIDGET-12", 37.000000m, "BASE", "CASE", 3.083333m, false, 3.000000m, 1.000000m);
        Assert.Equal(conversion, RoundTrip(ConversionResultCodec.Instance, conversion));
        var batch = RoundTrip(ItemBatchCodec.Instance, new ItemBatch([FullItem], ["NOPE"]));
        Assert.Single(batch.Items);
        Assert.Equal(["NOPE"], batch.Missing);
    }

    [Fact]
    public void Every_PIM_request_round_trips()
    {
        var byId = new ItemCatalogGetByIdRequest(Id);
        Assert.Equal(byId, RoundTrip(ItemCatalogGetByIdRequestCodec.Instance, byId));
        var bySku = new ItemCatalogGetBySkuRequest("WIDGET-12");
        Assert.Equal(bySku, RoundTrip(ItemCatalogGetBySkuRequestCodec.Instance, bySku));
        var many = RoundTrip(ItemCatalogGetManyBySkuRequestCodec.Instance, new ItemCatalogGetManyBySkuRequest(["WIDGET-12", "NOPE"]));
        Assert.Equal(["WIDGET-12", "NOPE"], many.Skus);
        foreach (var cursor in new[] { null, "c" })
        {
            var list = new ItemCatalogListItemsRequest(cursor, 100);
            Assert.Equal(list, RoundTrip(ItemCatalogListItemsRequestCodec.Instance, list));
        }

        var convert = new ItemCatalogConvertRequest(Id, 37.000000m, "EA", "CASE");
        Assert.Equal(convert, RoundTrip(ItemCatalogConvertRequestCodec.Instance, convert));
        var convertBySku = new ItemCatalogConvertBySkuRequest("WIDGET-12", 1.000000m, "PALLET", "BASE");
        Assert.Equal(convertBySku, RoundTrip(ItemCatalogConvertBySkuRequestCodec.Instance, convertBySku));
    }

    /// <summary>The demo item's JSON is byte for byte what the Rust demo server sent in scene 2 (arch-rpc-demo).</summary>
    [Fact]
    public void The_demo_items_JSON_matches_the_Rust_servers()
    {
        const string rust = """{"id":{"value":"0190f1b2-0000-7000-8000-000000000002"},"sku":"WIDGET-12","base_unit_code":"EA","descriptions":[{"locale_code":"en-US","channel_code":"WEB","description":"Steel widget, 12 per case"}],"pack_levels":[{"level_role_code":"BASE","gtin":"00012345678905","base_unit_quantity":"1.000000","dimensions":{"length":"2.000000","width":"1.000000","height":"1.000000","unit_code":"IN"},"weight":{"gross":"0.250000","net":"0.200000","unit_code":"LB"}},{"level_role_code":"CASE","package_type_code":"BOX","gtin":"10012345678902","contents":{"contained_level_role_code":"BASE","quantity":"12.000000"},"base_unit_quantity":"12.000000","dimensions":{"length":"12.000000","width":"8.000000","height":"4.000000","unit_code":"IN"},"weight":{"gross":"3.500000","net":"3.000000","unit_code":"LB"}}]}""";
        Assert.Equal(rust, WireCodec.EncodeJson(ItemCodec.Instance, DemoCatalog.Item));
    }
}
