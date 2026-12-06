using Crossdock.Contracts;
using Crossdock.Contracts.Pim;
using Crossdock.Pim.Data;
using Crossdock.Pim.Data.Entities;
using Crossdock.Pim.Domain;
using Microsoft.EntityFrameworkCore;

namespace Crossdock.Pim.Catalog;

/// <summary>
/// Reads items from the PIM database. Every query is a primary key or unique index lookup (checked by the query-plan test):
/// one query for the items, then one per child table filtered by ItemId.
/// </summary>
internal sealed class ItemCatalog(PimDbContext db) : IItemCatalog
{
    public async Task<Result<ItemDto, CatalogError>> GetByIdAsync(Guid id, CancellationToken cancellationToken = default)
    {
        var item = await db.Items.AsNoTracking().Where(i => i.Id == id).SingleOrDefaultAsync(cancellationToken);
        return item is null
            ? Result<ItemDto, CatalogError>.Failure(new CatalogError(CatalogErrorCode.ItemNotFound, $"No item has id {id}."))
            : Result<ItemDto, CatalogError>.Success((await AssembleAsync([item], cancellationToken))[0]);
    }

    public async Task<Result<ItemDto, CatalogError>> GetBySkuAsync(string sku, CancellationToken cancellationToken = default)
    {
        var item = await db.Items.AsNoTracking().Where(i => i.Sku == sku).SingleOrDefaultAsync(cancellationToken);
        return item is null
            ? Result<ItemDto, CatalogError>.Failure(new CatalogError(CatalogErrorCode.ItemNotFound, $"No item has SKU '{sku}'."))
            : Result<ItemDto, CatalogError>.Success((await AssembleAsync([item], cancellationToken))[0]);
    }

    public async Task<Result<ItemPageDto, CatalogError>> ListAsync(string? cursor, int limit, CancellationToken cancellationToken = default)
    {
        if (limit is < 1 or > IItemCatalog.MaxPageSize)
            return Result<ItemPageDto, CatalogError>.Failure(new CatalogError(
                CatalogErrorCode.InvalidLimit, $"limit must be between 1 and {IItemCatalog.MaxPageSize}; it was {limit}."));

        Guid after;
        if (cursor is null)
        {
            // The first page starts after the lowest possible key, so it is the same index range search as every other page.
            after = Guid.Empty;
        }
        else if (!ItemCursor.TryDecode(cursor, out after))
        {
            return Result<ItemPageDto, CatalogError>.Failure(new CatalogError(CatalogErrorCode.InvalidCursor, "The cursor is not valid."));
        }

        // Fetch one extra row to learn whether there is a next page.
        var items = await db.Items.AsNoTracking()
            .Where(i => i.Id.CompareTo(after) > 0)
            .OrderBy(i => i.Id)
            .Take(limit + 1)
            .ToListAsync(cancellationToken);

        var page = items.Take(limit).ToList();
        var next = items.Count > limit ? ItemCursor.Encode(page[^1].Id) : null;
        return Result<ItemPageDto, CatalogError>.Success(new ItemPageDto(await AssembleAsync(page, cancellationToken), next));
    }

    public async Task<Result<ConversionResult, ConversionError>> ConvertAsync(
        Guid itemId, decimal quantity, string from, string to, CancellationToken cancellationToken = default)
    {
        var item = await db.Items.AsNoTracking().Where(i => i.Id == itemId).SingleOrDefaultAsync(cancellationToken);
        return item is null
            ? Result<ConversionResult, ConversionError>.Failure(new ConversionError(ConversionErrorCode.ItemNotFound, $"No item has id {itemId}."))
            : await ConvertAsync(item, quantity, from, to, cancellationToken);
    }

    public async Task<Result<ConversionResult, ConversionError>> ConvertBySkuAsync(
        string sku, decimal quantity, string from, string to, CancellationToken cancellationToken = default)
    {
        var item = await db.Items.AsNoTracking().Where(i => i.Sku == sku).SingleOrDefaultAsync(cancellationToken);
        return item is null
            ? Result<ConversionResult, ConversionError>.Failure(new ConversionError(ConversionErrorCode.ItemNotFound, $"No item has SKU '{sku}'."))
            : await ConvertAsync(item, quantity, from, to, cancellationToken);
    }

    private async Task<Result<ConversionResult, ConversionError>> ConvertAsync(
        Item item, decimal quantity, string from, string to, CancellationToken cancellationToken)
    {
        IReadOnlyList<Guid> ids = [item.Id];
        var roles = await ForItems(db.PackLevels, ids).Select(l => l.LevelRoleCode).ToListAsync(cancellationToken);
        var contents = await ForItems(db.PackLevelContents, ids).ToListAsync(cancellationToken);
        var pallets = await ForItems(db.PalletConfigs, ids).ToListAsync(cancellationToken);
        var hierarchy = Hierarchy(roles, contents, pallets, packageTypeRoles: []);

        var knownRoles = new HashSet<string>(StringComparer.Ordinal);
        foreach (var code in new[] { from, to }.Distinct(StringComparer.Ordinal))
        {
            if (await db.PackLevelRoles.AsNoTracking().AnyAsync(r => r.Code == code, cancellationToken))
                knownRoles.Add(code);
        }

        return PackConversion.Convert(item.Id, item.Sku, hierarchy, knownRoles.Contains, quantity, from, to);
    }

    private async Task<IReadOnlyList<ItemDto>> AssembleAsync(IReadOnlyList<Item> items, CancellationToken cancellationToken)
    {
        if (items.Count == 0)
            return [];

        var ids = items.Select(i => i.Id).ToList();
        var descriptions = (await ForItems(db.ItemDescriptions, ids).ToListAsync(cancellationToken)).ToLookup(d => d.ItemId);
        var levels = (await ForItems(db.PackLevels, ids).ToListAsync(cancellationToken)).ToLookup(l => l.ItemId);
        var packageTypes = (await ForItems(db.PackLevelPackageTypes, ids).ToListAsync(cancellationToken)).ToLookup(p => p.ItemId);
        var contents = (await ForItems(db.PackLevelContents, ids).ToListAsync(cancellationToken)).ToLookup(c => c.ItemId);
        var pallets = (await ForItems(db.PalletConfigs, ids).ToListAsync(cancellationToken)).ToLookup(p => p.ItemId);
        var gtins = (await ForItems(db.PackLevelGtins, ids).ToListAsync(cancellationToken)).ToLookup(g => g.ItemId);

        return items.Select(item =>
        {
            var itemLevels = levels[item.Id].ToList();
            var itemPackageTypes = packageTypes[item.Id].ToDictionary(p => p.LevelRoleCode, p => p.PackageTypeCode);
            var itemContents = contents[item.Id].ToDictionary(c => c.LevelRoleCode);
            var itemPallets = pallets[item.Id].ToDictionary(p => p.LevelRoleCode);
            var itemGtins = gtins[item.Id].ToDictionary(g => g.LevelRoleCode, g => g.Gtin);
            var hierarchy = Hierarchy(itemLevels.Select(l => l.LevelRoleCode), itemContents.Values, itemPallets.Values, itemPackageTypes.Keys);

            return new ItemDto(
                item.Id,
                item.Sku,
                item.BaseUnitCode,
                descriptions[item.Id]
                    .OrderBy(d => d.LocaleCode, StringComparer.Ordinal).ThenBy(d => d.ChannelCode, StringComparer.Ordinal)
                    .Select(d => new ItemDescriptionDto(d.LocaleCode, d.ChannelCode, d.Text))
                    .ToList(),
                itemLevels
                    .OrderBy(l => hierarchy.BaseUnitQuantity(l.LevelRoleCode))
                    .Select(l => new PackLevelDto(
                        l.LevelRoleCode,
                        itemPackageTypes.GetValueOrDefault(l.LevelRoleCode),
                        itemGtins.GetValueOrDefault(l.LevelRoleCode),
                        itemContents.TryGetValue(l.LevelRoleCode, out var c) ? new PackLevelContentsDto(c.ContainedLevelRoleCode, c.Quantity) : null,
                        itemPallets.TryGetValue(l.LevelRoleCode, out var p) ? new PalletConfigDto(p.ContainedLevelRoleCode, p.Ti, p.Hi, p.Ti * p.Hi) : null,
                        hierarchy.BaseUnitQuantity(l.LevelRoleCode),
                        new DimensionsDto(l.Length, l.Width, l.Height, l.LengthUnitCode),
                        new WeightDto(l.GrossWeight, l.NetWeight, l.WeightUnitCode)))
                    .ToList());
        }).ToList();
    }

    internal static PackHierarchy Hierarchy(
        IEnumerable<string> roles,
        IEnumerable<PackLevelContents> contents,
        IEnumerable<PalletConfig> pallets,
        IEnumerable<string> packageTypeRoles)
    {
        var contentsByRole = contents.ToDictionary(c => c.LevelRoleCode);
        var palletsByRole = pallets.ToDictionary(p => p.LevelRoleCode);
        var packaged = packageTypeRoles.ToHashSet(StringComparer.Ordinal);
        return new PackHierarchy(roles.Select(role => new PackLevelNode(
            role,
            contentsByRole.TryGetValue(role, out var c) ? new Containment(c.ContainedLevelRoleCode, c.Quantity) : null,
            palletsByRole.TryGetValue(role, out var p) ? new PalletPattern(p.ContainedLevelRoleCode, p.Ti, p.Hi) : null,
            packaged.Contains(role))));
    }

    // One item: an equality lookup. Several: an IN list. Both search the primary key, which starts with ItemId.
    private static IQueryable<T> ForItems<T>(IQueryable<T> rows, IReadOnlyList<Guid> ids)
        where T : class, IItemOwned
    {
        var query = rows.AsNoTracking();
        if (ids.Count == 1)
        {
            var id = ids[0];
            return query.Where(r => r.ItemId == id);
        }

        return query.Where(r => ids.Contains(r.ItemId));
    }
}
