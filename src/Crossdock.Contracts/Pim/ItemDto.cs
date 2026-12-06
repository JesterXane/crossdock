namespace Crossdock.Contracts.Pim;

/// <summary>An item with its descriptions and every pack level it supports.</summary>
public sealed record ItemDto(
    Guid Id,
    string Sku,
    string BaseUnitCode,
    IReadOnlyList<ItemDescriptionDto> Descriptions,
    IReadOnlyList<PackLevelDto> PackLevels);

public sealed record ItemDescriptionDto(string LocaleCode, string ChannelCode, string Text);

/// <summary>
/// One level of an item's pack hierarchy, keyed by its role (BASE, INNER, CASE, PALLET).
/// <see cref="BaseUnitQuantity"/> is computed from the hierarchy, never stored.
/// </summary>
public sealed record PackLevelDto(
    string LevelRoleCode,
    string? PackageTypeCode,
    string? Gtin,
    PackLevelContentsDto? Contents,
    PalletConfigDto? PalletConfig,
    decimal BaseUnitQuantity,
    DimensionsDto Dimensions,
    WeightDto Weight);

/// <summary>What an INNER or CASE level directly contains, for example 12 BASE.</summary>
public sealed record PackLevelContentsDto(string ContainedLevelRoleCode, decimal Quantity);

/// <summary>A pallet built from Ti units per layer and Hi layers. Quantity = Ti × Hi.</summary>
public sealed record PalletConfigDto(string ContainedLevelRoleCode, int Ti, int Hi, int Quantity);

public sealed record DimensionsDto(decimal Length, decimal Width, decimal Height, string UnitCode);

public sealed record WeightDto(decimal Gross, decimal Net, string UnitCode);

/// <summary>One page of items in Id order. <see cref="NextCursor"/> is null on the last page.</summary>
public sealed record ItemPageDto(IReadOnlyList<ItemDto> Items, string? NextCursor);
