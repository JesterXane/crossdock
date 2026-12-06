namespace Crossdock.Pim.Data.Entities;

/// <summary>A sellable item. The BASE level of its pack hierarchy is the each.</summary>
internal sealed class Item
{
    public Guid Id { get; set; }
    public string Sku { get; set; } = "";

    /// <summary>A COUNT unit (EA).</summary>
    public string BaseUnitCode { get; set; } = "";
}

/// <summary>An item's description text for one locale and channel.</summary>
internal sealed class ItemDescription : IItemOwned
{
    public Guid ItemId { get; set; }
    public string LocaleCode { get; set; } = "";
    public string ChannelCode { get; set; } = "";
    public string Text { get; set; } = "";
}

/// <summary>One level of an item's pack hierarchy, keyed by role, with its dimensions and weights.</summary>
internal sealed class PackLevel : IItemOwned
{
    public Guid ItemId { get; set; }
    public string LevelRoleCode { get; set; } = "";
    public decimal Length { get; set; }
    public decimal Width { get; set; }
    public decimal Height { get; set; }
    public string LengthUnitCode { get; set; } = "";
    public decimal GrossWeight { get; set; }
    public decimal NetWeight { get; set; }
    public string WeightUnitCode { get; set; } = "";
}

/// <summary>The Rec 21 package type of a non-BASE level.</summary>
internal sealed class PackLevelPackageType : IItemOwned
{
    public Guid ItemId { get; set; }
    public string LevelRoleCode { get; set; } = "";
    public string PackageTypeCode { get; set; } = "";
}

/// <summary>What an INNER or CASE level directly contains.</summary>
internal sealed class PackLevelContents : IItemOwned
{
    public Guid ItemId { get; set; }
    public string LevelRoleCode { get; set; } = "";
    public string ContainedLevelRoleCode { get; set; } = "";
    public decimal Quantity { get; set; }
}

/// <summary>The PALLET level: Ti units of the contained level per layer, Hi layers. Quantity = Ti × Hi, never stored.</summary>
internal sealed class PalletConfig : IItemOwned
{
    public Guid ItemId { get; set; }
    public string LevelRoleCode { get; set; } = "";
    public string ContainedLevelRoleCode { get; set; } = "";
    public int Ti { get; set; }
    public int Hi { get; set; }
}

/// <summary>The GTIN of one level, as 14 digits.</summary>
internal sealed class PackLevelGtin : IItemOwned
{
    public Guid ItemId { get; set; }
    public string LevelRoleCode { get; set; } = "";
    public string Gtin { get; set; } = "";
}

/// <summary>A row that belongs to one item, so the catalog can load it with the item.</summary>
internal interface IItemOwned
{
    Guid ItemId { get; }
}
