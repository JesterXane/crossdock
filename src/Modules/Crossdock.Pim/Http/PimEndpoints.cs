using System.Globalization;
using Crossdock.Kernel;
using Crossdock.Pim.Contracts;
using Microsoft.AspNetCore.Builder;
using Microsoft.AspNetCore.Http;
using Microsoft.AspNetCore.Http.HttpResults;
using Microsoft.AspNetCore.Routing;
using CatalogError = Crossdock.Kernel.Error<Crossdock.Pim.Contracts.CatalogErrorCode>;
using ConversionError = Crossdock.Kernel.Error<Crossdock.Pim.Contracts.ConversionErrorCode>;

namespace Crossdock.Pim.Http;

/// <summary>
/// The PIM HTTP API, version 1. Every failure is a Problem Details response (RFC 9457) with a typed error code in the
/// "code" extension.
/// </summary>
internal static class PimEndpoints
{
    public const string BasePath = "/api/pim/v1";

    // Failure codes raised by the HTTP layer itself, before the catalog is called.
    public const string InvalidItemId = "InvalidItemId";
    public const string InvalidQuantity = "InvalidQuantity";

    public static void Map(IEndpointRouteBuilder endpoints)
    {
        var items = endpoints.MapGroup(BasePath + "/items").WithTags("PIM");

        items.MapGet("/", ListItems)
            .WithName("ListItems")
            .WithSummary("Lists items in Id order, one page at a time (keyset paging).");
        items.MapGet("/{id}", GetItemById)
            .WithName("GetItemById")
            .WithSummary("Gets an item by its Id.");
        items.MapGet("/by-sku/{sku}", GetItemBySku)
            .WithName("GetItemBySku")
            .WithSummary("Gets an item by its SKU.");
        items.MapGet("/{id}/conversions", ConvertById)
            .WithName("ConvertById")
            .WithSummary("Converts a quantity between two pack levels of an item (BASE, INNER, CASE, PALLET; EA = BASE).");
        items.MapGet("/by-sku/{sku}/conversions", ConvertBySku)
            .WithName("ConvertBySku")
            .WithSummary("Converts a quantity between two pack levels of the item with this SKU.");
    }

    private static async Task<Results<Ok<Page<Item>>, ProblemHttpResult>> ListItems(
        IItemCatalog catalog, string? cursor, string? limit, CancellationToken cancellationToken)
    {
        var pageSize = IItemCatalog.DefaultPageSize;
        if (limit is not null && !int.TryParse(limit, NumberStyles.None, CultureInfo.InvariantCulture, out pageSize))
            return Problem(StatusCodes.Status400BadRequest, nameof(CatalogErrorCode.InvalidLimit),
                $"limit must be a whole number between 1 and {IItemCatalog.MaxPageSize}.");

        var result = await catalog.ListItemsAsync(cursor, pageSize, cancellationToken);
        return result.IsSuccess ? TypedResults.Ok(result.Value) : Problem(result.Error);
    }

    private static async Task<Results<Ok<Item>, ProblemHttpResult>> GetItemById(
        IItemCatalog catalog, string id, CancellationToken cancellationToken)
    {
        if (!Guid.TryParse(id, out var itemId))
            return Problem(StatusCodes.Status400BadRequest, InvalidItemId, $"'{id}' is not a valid item id.");

        var result = await catalog.GetByIdAsync(new ItemId(itemId), cancellationToken);
        return result.IsSuccess ? TypedResults.Ok(result.Value) : Problem(result.Error);
    }

    private static async Task<Results<Ok<Item>, ProblemHttpResult>> GetItemBySku(
        IItemCatalog catalog, string sku, CancellationToken cancellationToken)
    {
        var result = await catalog.GetBySkuAsync(sku, cancellationToken);
        return result.IsSuccess ? TypedResults.Ok(result.Value) : Problem(result.Error);
    }

    private static async Task<Results<Ok<ConversionResult>, ProblemHttpResult>> ConvertById(
        IItemCatalog catalog, string id, string? qty, string? from, string? to, CancellationToken cancellationToken)
    {
        if (!Guid.TryParse(id, out var itemId))
            return Problem(StatusCodes.Status400BadRequest, InvalidItemId, $"'{id}' is not a valid item id.");
        if (!TryParseQuantity(qty, out var quantity))
            return QuantityProblem(qty);

        var result = await catalog.ConvertAsync(new ItemId(itemId), quantity, from ?? "", to ?? "", cancellationToken);
        return result.IsSuccess ? TypedResults.Ok(result.Value) : Problem(result.Error);
    }

    private static async Task<Results<Ok<ConversionResult>, ProblemHttpResult>> ConvertBySku(
        IItemCatalog catalog, string sku, string? qty, string? from, string? to, CancellationToken cancellationToken)
    {
        if (!TryParseQuantity(qty, out var quantity))
            return QuantityProblem(qty);

        var result = await catalog.ConvertBySkuAsync(sku, quantity, from ?? "", to ?? "", cancellationToken);
        return result.IsSuccess ? TypedResults.Ok(result.Value) : Problem(result.Error);
    }

    private static bool TryParseQuantity(string? qty, out decimal quantity) =>
        decimal.TryParse(qty, NumberStyles.Number, CultureInfo.InvariantCulture, out quantity);

    private static ProblemHttpResult QuantityProblem(string? qty) =>
        Problem(StatusCodes.Status400BadRequest, InvalidQuantity,
            qty is null ? "qty is required." : $"qty '{qty}' is not a number.");

    private static ProblemHttpResult Problem(CatalogError error) => Problem(
        error.Code == CatalogErrorCode.ItemNotFound ? StatusCodes.Status404NotFound : StatusCodes.Status400BadRequest,
        error.Code.ToString(),
        error.Message);

    private static ProblemHttpResult Problem(ConversionError error) => Problem(
        error.Code switch
        {
            ConversionErrorCode.ItemNotFound => StatusCodes.Status404NotFound,
            ConversionErrorCode.UnknownUnit => StatusCodes.Status400BadRequest,
            _ => StatusCodes.Status422UnprocessableEntity,
        },
        error.Code.ToString(),
        error.Message);

    private static ProblemHttpResult Problem(int status, string code, string detail) =>
        TypedResults.Problem(
            detail: detail,
            statusCode: status,
            title: Title(code),
            extensions: new Dictionary<string, object?> { ["code"] = code });

    private static string Title(string code) => code switch
    {
        nameof(CatalogErrorCode.ItemNotFound) => "Item not found",
        nameof(CatalogErrorCode.InvalidCursor) => "Invalid cursor",
        nameof(CatalogErrorCode.InvalidLimit) => "Invalid limit",
        nameof(ConversionErrorCode.UnknownUnit) => "Unknown unit",
        nameof(ConversionErrorCode.UnitNotSupportedByItem) => "Unit not supported by item",
        nameof(ConversionErrorCode.QuantityOutOfRange) => "Quantity out of range",
        InvalidItemId => "Invalid item id",
        InvalidQuantity => "Invalid quantity",
        _ => "Request failed",
    };
}
