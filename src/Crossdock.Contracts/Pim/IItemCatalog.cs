namespace Crossdock.Contracts.Pim;

/// <summary>Read access to the product catalog. Mirrors the HTTP API under /api/pim/v1.</summary>
public interface IItemCatalog
{
    public const int DefaultPageSize = 100;
    public const int MaxPageSize = 1000;

    Task<Result<ItemDto, CatalogError>> GetByIdAsync(Guid id, CancellationToken cancellationToken = default);

    Task<Result<ItemDto, CatalogError>> GetBySkuAsync(string sku, CancellationToken cancellationToken = default);

    /// <summary>Keyset paging in Id order. Pass null for the first page, then the previous page's NextCursor.</summary>
    Task<Result<ItemPageDto, CatalogError>> ListAsync(string? cursor, int limit, CancellationToken cancellationToken = default);

    /// <summary>
    /// Converts a quantity between two levels of an item. <paramref name="from"/> and <paramref name="to"/> are
    /// level role codes (BASE, INNER, CASE, PALLET) or EA as an alias for BASE.
    /// </summary>
    Task<Result<ConversionResult, ConversionError>> ConvertAsync(Guid itemId, decimal quantity, string from, string to, CancellationToken cancellationToken = default);

    Task<Result<ConversionResult, ConversionError>> ConvertBySkuAsync(string sku, decimal quantity, string from, string to, CancellationToken cancellationToken = default);
}
