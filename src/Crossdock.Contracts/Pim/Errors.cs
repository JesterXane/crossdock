namespace Crossdock.Contracts.Pim;

public enum CatalogErrorCode
{
    ItemNotFound,
    InvalidCursor,
    InvalidLimit,
}

/// <summary>An expected failure of an item lookup or listing.</summary>
public sealed record CatalogError(CatalogErrorCode Code, string Message);

public enum ConversionErrorCode
{
    ItemNotFound,

    /// <summary>The unit code is not a pack level role (BASE, INNER, CASE, PALLET) or the alias EA.</summary>
    UnknownUnit,

    /// <summary>The unit is a known level role, but the item has no level with that role.</summary>
    UnitNotSupportedByItem,

    /// <summary>The converted quantity is too large to represent.</summary>
    QuantityOutOfRange,
}

/// <summary>An expected failure of a unit conversion.</summary>
public sealed record ConversionError(ConversionErrorCode Code, string Message);
