using Crossdock.Kernel;
using Crossdock.Pim.Contracts;
using Crossdock.Pim.Contracts.Wire;

namespace Crossdock.Rpc.Demo;

/// <summary>
/// The checks <c>call</c> runs against any <c>ItemCatalog</c> server of the demo item, in C# or Rust: the same calls
/// and expected outcomes as the Rust demo's <c>call pim</c>.
/// </summary>
public static class Checks
{
    /// <summary>Two items are the same when their cxw bytes are: records holding lists compare by reference in C#.</summary>
    private static bool Same(Item a, Item b) =>
        WireCodec.Encode(ItemCodec.Instance, a).AsSpan().SequenceEqual(WireCodec.Encode(ItemCodec.Instance, b));

    public static string Show(Item i) =>
        $"Item {i.Sku} ({i.Id.Value}, base unit {i.BaseUnitCode}): " +
        string.Join(", ", i.PackLevels.Select(l => $"{l.LevelRoleCode} x{l.BaseUnitQuantity}"));

    private static string Show<T, C>(Result<T, Error<C>> r, Func<T, string> value)
        where T : notnull
        where C : notnull =>
        r.IsSuccess ? value(r.Value) : $"{r.Error.Code}: {r.Error.Message}";

    /// <summary>Runs every check, writing one line each; returns whether all passed.</summary>
    public static async Task<bool> RunAsync(IItemCatalog client, TextWriter output)
    {
        var failed = 0;

        void Check(string what, string shown, bool ok)
        {
            output.WriteLine($"{(ok ? "ok  " : "FAIL")} {what} -> {shown}");
            if (!ok)
            {
                failed++;
            }
        }

        var item = DemoCatalog.Item;
        var r = await client.GetBySkuAsync(DemoCatalog.Sku);
        Check("GetBySkuAsync(\"WIDGET-12\")", Show(r, Show), r.IsSuccess && Same(r.Value, item));

        r = await client.GetByIdAsync(new ItemId(DemoCatalog.ItemGuid));
        Check("GetByIdAsync(the item's id)", Show(r, Show), r.IsSuccess && Same(r.Value, item));

        r = await client.GetBySkuAsync("NOPE");
        Check("GetBySkuAsync(\"NOPE\")", Show(r, Show), r.IsFailure && r.Error.Code == CatalogErrorCode.ItemNotFound);

        var batch = await client.GetManyBySkuAsync([DemoCatalog.Sku, "NOPE"]);
        Check(
            "GetManyBySkuAsync([WIDGET-12, NOPE])",
            Show(batch, b => $"{b.Items.Count} item(s), missing [{string.Join(", ", b.Missing)}]"),
            batch.IsSuccess && batch.Value.Items.Count == 1 && Same(batch.Value.Items[0], item) && batch.Value.Missing.SequenceEqual(["NOPE"]));

        var page = await client.ListItemsAsync(null, 100);
        Check(
            "ListItemsAsync(no cursor, 100)",
            Show(page, p => $"{p.Items.Count} item(s), next cursor {p.NextCursor ?? "none"}"),
            page.IsSuccess && page.Value.Items.Count == 1 && Same(page.Value.Items[0], item) && page.Value.NextCursor is null);

        page = await client.ListItemsAsync("x", 100);
        Check("ListItemsAsync(\"x\", 100)", Show(page, _ => "a page"), page.IsFailure && page.Error.Code == CatalogErrorCode.InvalidCursor);

        var c = await client.ConvertAsync(new ItemId(DemoCatalog.ItemGuid), 37m, "EA", "CASE");
        Check(
            "ConvertAsync(37, EA, CASE)",
            Show(c, v => $"{v.Quantity} {v.FromLevelRoleCode} = {v.ConvertedQuantity} {v.ToLevelRoleCode} (whole {v.WholeQuantity}, remainder {v.Remainder} {v.FromLevelRoleCode}, whole units: {v.IsWholeUnits})"),
            c.IsSuccess && c.Value.ConvertedQuantity == 3.083333m && c.Value.WholeQuantity == 3m && c.Value.Remainder == 1m
                && !c.Value.IsWholeUnits && c.Value.FromLevelRoleCode == "BASE");

        c = await client.ConvertAsync(new ItemId(DemoCatalog.ItemGuid), 1m, "BOX", "CASE");
        Check("ConvertAsync(1, BOX, CASE)", Show(c, _ => "a result"), c.IsFailure && c.Error.Code == ConversionErrorCode.UnknownUnit);

        c = await client.ConvertBySkuAsync(DemoCatalog.Sku, 1m, "PALLET", "BASE");
        Check(
            "ConvertBySkuAsync(WIDGET-12, 1, PALLET, BASE)",
            Show(c, _ => "a result"),
            c.IsFailure && c.Error.Code == ConversionErrorCode.UnitNotSupportedByItem);

        page = await client.ListItemsAsync(null, 0);
        Check("ListItemsAsync(no cursor, 0)", Show(page, _ => "a page"), page.IsFailure && page.Error.Code == CatalogErrorCode.InvalidLimit);

        return failed == 0;
    }
}
