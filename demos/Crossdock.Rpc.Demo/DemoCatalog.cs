using Crossdock.Kernel;
using Crossdock.Pim.Contracts;

namespace Crossdock.Rpc.Demo;

/// <summary>
/// PIM's real <see cref="IItemCatalog"/> contract, served from one in-memory item. The Rust demo
/// (<c>arch/demos/arch-rpc-demo/src/pim.rs</c>) serves the same item with the same rules, so either client can check
/// either server.
/// </summary>
public sealed class DemoCatalog : IItemCatalog
{
    public static readonly Guid ItemGuid = Guid.Parse("0190f1b2-0000-7000-8000-000000000002");

    public const string Sku = "WIDGET-12";

    /// <summary>A widget sold by the each (BASE) and in cases of 12.</summary>
    public static Item Item { get; } = new(
        new ItemId(ItemGuid),
        Sku,
        "EA",
        [new ItemDescription("en-US", "WEB", "Steel widget, 12 per case")],
        [
            new PackLevel("BASE", null, "00012345678905", null, null, 1m, new Dimensions(2m, 1m, 1m, "IN"), new Weight(0.25m, 0.2m, "LB")),
            new PackLevel(
                "CASE", "BOX", "10012345678902", new PackLevelContents("BASE", 12m), null, 12m,
                new Dimensions(12m, 8m, 4m, "IN"), new Weight(3.5m, 3m, "LB")),
        ]);

    private static Result<Item, Error<CatalogErrorCode>> BySku(string sku) =>
        sku == Sku
            ? Result<Item, Error<CatalogErrorCode>>.Success(Item)
            : Result<Item, Error<CatalogErrorCode>>.Failure(new(CatalogErrorCode.ItemNotFound, $"No item has the SKU {sku}."));

    public Task<Result<Item, Error<CatalogErrorCode>>> GetByIdAsync(ItemId id, CancellationToken cancellationToken = default) =>
        Task.FromResult(id.Value == ItemGuid
            ? Result<Item, Error<CatalogErrorCode>>.Success(Item)
            : Result<Item, Error<CatalogErrorCode>>.Failure(new(CatalogErrorCode.ItemNotFound, $"No item has the id {id.Value}.")));

    public Task<Result<Item, Error<CatalogErrorCode>>> GetBySkuAsync(string sku, CancellationToken cancellationToken = default) =>
        Task.FromResult(BySku(sku));

    public Task<Result<ItemBatch, Error<CatalogErrorCode>>> GetManyBySkuAsync(
        IReadOnlyList<string> skus, CancellationToken cancellationToken = default)
    {
        if (skus.Count > IItemCatalog.MaxPageSize)
        {
            return Task.FromResult(Result<ItemBatch, Error<CatalogErrorCode>>.Failure(
                new(CatalogErrorCode.InvalidLimit, $"At most {IItemCatalog.MaxPageSize} SKUs can be asked for at once.")));
        }

        var items = skus.Where(s => s == Sku).Select(_ => Item).ToList();
        var missing = skus.Where(s => s != Sku).ToList();
        return Task.FromResult(Result<ItemBatch, Error<CatalogErrorCode>>.Success(new ItemBatch(items, missing)));
    }

    public Task<Result<Page<Item>, Error<CatalogErrorCode>>> ListItemsAsync(
        string? cursor, int limit, CancellationToken cancellationToken = default)
    {
        if (limit < 1 || limit > IItemCatalog.MaxPageSize)
        {
            return Task.FromResult(Result<Page<Item>, Error<CatalogErrorCode>>.Failure(
                new(CatalogErrorCode.InvalidLimit, $"The limit must be 1 to {IItemCatalog.MaxPageSize}, not {limit}.")));
        }

        if (cursor is not null)
        {
            return Task.FromResult(Result<Page<Item>, Error<CatalogErrorCode>>.Failure(
                new(CatalogErrorCode.InvalidCursor, $"The cursor {cursor} is not valid.")));
        }

        return Task.FromResult(Result<Page<Item>, Error<CatalogErrorCode>>.Success(new Page<Item>([Item], null)));
    }

    public Task<Result<ConversionResult, Error<ConversionErrorCode>>> ConvertAsync(
        ItemId itemId, decimal quantity, string from, string to, CancellationToken cancellationToken = default) =>
        Task.FromResult(itemId.Value == ItemGuid
            ? Convert(quantity, from, to)
            : Result<ConversionResult, Error<ConversionErrorCode>>.Failure(
                new(ConversionErrorCode.ItemNotFound, $"No item has the id {itemId.Value}.")));

    public Task<Result<ConversionResult, Error<ConversionErrorCode>>> ConvertBySkuAsync(
        string sku, decimal quantity, string from, string to, CancellationToken cancellationToken = default) =>
        Task.FromResult(sku == Sku
            ? Convert(quantity, from, to)
            : Result<ConversionResult, Error<ConversionErrorCode>>.Failure(
                new(ConversionErrorCode.ItemNotFound, $"No item has the SKU {sku}.")));

    /// <summary>
    /// The base units in one unit of <paramref name="code"/>, as PIM's <c>PackConversion</c> resolves a unit code: EA
    /// is BASE, an unknown code is <c>unknown_unit</c>, and a known role the item lacks is
    /// <c>unit_not_supported_by_item</c>.
    /// </summary>
    private static (string Role, decimal Base)? BaseUnits(string code, out Error<ConversionErrorCode>? error)
    {
        error = null;
        switch (code)
        {
            case "BASE" or "EA":
                return ("BASE", 1m);
            case "CASE":
                return ("CASE", 12m);
            case "INNER" or "PALLET":
                error = new(ConversionErrorCode.UnitNotSupportedByItem, $"Item {Sku} has no {code} level. Its levels are BASE, CASE.");
                return null;
            default:
                error = new(ConversionErrorCode.UnknownUnit, $"Unknown unit '{code}'. Use a pack level role (BASE, INNER, CASE, PALLET) or EA for BASE.");
                return null;
        }
    }

    /// <summary>Converts as PIM's <c>PackConversion</c> does, with the quantities at the contract's scale 6 (rounded to even).</summary>
    private static Result<ConversionResult, Error<ConversionErrorCode>> Convert(decimal quantity, string from, string to)
    {
        if (BaseUnits(from, out var fromError) is not { } f)
        {
            return Result<ConversionResult, Error<ConversionErrorCode>>.Failure(fromError!);
        }

        if (BaseUnits(to, out var toError) is not { } t)
        {
            return Result<ConversionResult, Error<ConversionErrorCode>>.Failure(toError!);
        }

        try
        {
            var baseQuantity = quantity * f.Base;
            var converted = Math.Round(baseQuantity / t.Base, 6, MidpointRounding.ToEven);
            var whole = decimal.Truncate(baseQuantity / t.Base);
            var remainderInBase = baseQuantity - whole * t.Base;
            var remainder = Math.Round(remainderInBase / f.Base, 6, MidpointRounding.ToEven);
            return Result<ConversionResult, Error<ConversionErrorCode>>.Success(new ConversionResult(
                new ItemId(ItemGuid), Sku, quantity, f.Role, t.Role, converted, remainderInBase == 0, whole, remainder));
        }
        catch (OverflowException)
        {
            return Result<ConversionResult, Error<ConversionErrorCode>>.Failure(
                new(ConversionErrorCode.QuantityOutOfRange, $"Converting {quantity} {from} to {to} is out of range."));
        }
    }
}
