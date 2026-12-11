using Crossdock.Kernel;
using Crossdock.Pim.Contracts;
using Crossdock.Pim.Data;
using Crossdock.Pim.Data.Entities;
using Crossdock.Pim.Domain;
using Microsoft.EntityFrameworkCore;
using CatalogError = Crossdock.Kernel.Error<Crossdock.Pim.Contracts.CatalogErrorCode>;
using ConversionError = Crossdock.Kernel.Error<Crossdock.Pim.Contracts.ConversionErrorCode>;
using Item = Crossdock.Pim.Contracts.Item;
using ItemRow = Crossdock.Pim.Data.Entities.Item;
using PackLevelContentsRow = Crossdock.Pim.Data.Entities.PackLevelContents;
using PalletConfigRow = Crossdock.Pim.Data.Entities.PalletConfig;

namespace Crossdock.Pim.Catalog;

/// <summary>
/// Reads items from the PIM database. Every query is a primary key or unique index lookup (checked by the query-plan test):
/// one query for the items, then one per child table filtered by ItemId. A batch of SKUs (<see cref="GetManyBySkuAsync"/>)
/// takes the same seven queries as one SKU, with IN lists in place of equality.
/// </summary>
internal sealed class ItemCatalog(PimDbContext db) : IItemCatalog
{
    public async Task<Result<Item, CatalogError>> GetByIdAsync(ItemId id, CancellationToken cancellationToken = default)
    {
        var key = id.Value;
        var item = await db.Items.AsNoTracking().Where(i => i.Id == key).SingleOrDefaultAsync(cancellationToken);
        return item is null
            ? Result<Item, CatalogError>.Failure(new CatalogError(CatalogErrorCode.ItemNotFound, $"No item has id {key}."))
            : Result<Item, CatalogError>.Success((await AssembleAsync([item], cancellationToken))[0]);
    }

    public async Task<Result<Item, CatalogError>> GetBySkuAsync(string sku, CancellationToken cancellationToken = default)
    {
        var item = await db.Items.AsNoTracking().Where(i => i.Sku == sku).SingleOrDefaultAsync(cancellationToken);
        return item is null
            ? Result<Item, CatalogError>.Failure(new CatalogError(CatalogErrorCode.ItemNotFound, $"No item has SKU '{sku}'."))
            : Result<Item, CatalogError>.Success((await AssembleAsync([item], cancellationToken))[0]);
    }

    public async Task<Result<ItemBatch, CatalogError>> GetManyBySkuAsync(
        IReadOnlyList<string> skus, CancellationToken cancellationToken = default)
    {
        if (skus.Count > IItemCatalog.MaxPageSize)
            return Result<ItemBatch, CatalogError>.Failure(new CatalogError(
                CatalogErrorCode.InvalidLimit, $"At most {IItemCatalog.MaxPageSize} SKUs can be read in one call; {skus.Count} were given."));

        // Each SKU once, in the order first given. An empty batch reads nothing.
        var wanted = skus.Distinct(StringComparer.Ordinal).ToList();
        if (wanted.Count == 0)
            return Result<ItemBatch, CatalogError>.Success(new ItemBatch([], []));

        // One IN-list search of the unique SKU index, then the six child queries of AssembleAsync: seven in all.
        var rows = wanted.Count == 1
            ? await db.Items.AsNoTracking().Where(i => i.Sku == wanted[0]).ToListAsync(cancellationToken)
            : await db.Items.AsNoTracking().Where(i => wanted.Contains(i.Sku)).ToListAsync(cancellationToken);
        var bySku = rows.ToDictionary(i => i.Sku, StringComparer.Ordinal);
        var found = wanted.Where(bySku.ContainsKey).Select(sku => bySku[sku]).ToList();
        var missing = wanted.Where(sku => !bySku.ContainsKey(sku)).ToList();
        return Result<ItemBatch, CatalogError>.Success(new ItemBatch(await AssembleAsync(found, cancellationToken), missing));
    }

    public async Task<Result<Page<Item>, CatalogError>> ListItemsAsync(string? cursor, int limit, CancellationToken cancellationToken = default)
    {
        if (limit is < 1 or > IItemCatalog.MaxPageSize)
            return Result<Page<Item>, CatalogError>.Failure(new CatalogError(
                CatalogErrorCode.InvalidLimit, $"limit must be between 1 and {IItemCatalog.MaxPageSize}; it was {limit}."));

        Guid after;
        if (cursor is null)
        {
            // The first page starts after the lowest possible key, so it is the same index range search as every other page.
            after = Guid.Empty;
        }
        else if (!ItemCursor.TryDecode(cursor, out after))
        {
            return Result<Page<Item>, CatalogError>.Failure(new CatalogError(CatalogErrorCode.InvalidCursor, "The cursor is not valid."));
        }

        // Fetch one extra row to learn whether there is a next page.
        var items = await db.Items.AsNoTracking()
            .Where(i => i.Id.CompareTo(after) > 0)
            .OrderBy(i => i.Id)
            .Take(limit + 1)
            .ToListAsync(cancellationToken);

        var page = items.Take(limit).ToList();
        var next = items.Count > limit ? ItemCursor.Encode(page[^1].Id) : null;
        return Result<Page<Item>, CatalogError>.Success(new Page<Item>(await AssembleAsync(page, cancellationToken), next));
    }

    public async Task<Result<ConversionResult, ConversionError>> ConvertAsync(
        ItemId itemId, decimal quantity, string from, string to, CancellationToken cancellationToken = default)
    {
        var key = itemId.Value;
        var item = await db.Items.AsNoTracking().Where(i => i.Id == key).SingleOrDefaultAsync(cancellationToken);
        return item is null
            ? Result<ConversionResult, ConversionError>.Failure(new ConversionError(ConversionErrorCode.ItemNotFound, $"No item has id {key}."))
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
        ItemRow item, decimal quantity, string from, string to, CancellationToken cancellationToken)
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

    private async Task<IReadOnlyList<Item>> AssembleAsync(IReadOnlyList<ItemRow> items, CancellationToken cancellationToken)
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

            return new Item(
                new ItemId(item.Id),
                item.Sku,
                item.BaseUnitCode,
                descriptions[item.Id]
                    .OrderBy(d => d.LocaleCode, StringComparer.Ordinal).ThenBy(d => d.ChannelCode, StringComparer.Ordinal)
                    .Select(d => new Crossdock.Pim.Contracts.ItemDescription(d.LocaleCode, d.ChannelCode, d.Text))
                    .ToList(),
                itemLevels
                    .OrderBy(l => hierarchy.BaseUnitQuantity(l.LevelRoleCode))
                    .Select(l => new Crossdock.Pim.Contracts.PackLevel(
                        l.LevelRoleCode,
                        itemPackageTypes.GetValueOrDefault(l.LevelRoleCode),
                        itemGtins.GetValueOrDefault(l.LevelRoleCode),
                        itemContents.TryGetValue(l.LevelRoleCode, out var c) ? new Crossdock.Pim.Contracts.PackLevelContents(c.ContainedLevelRoleCode, c.Quantity) : null,
                        itemPallets.TryGetValue(l.LevelRoleCode, out var p) ? new Crossdock.Pim.Contracts.PalletConfig(p.ContainedLevelRoleCode, p.Ti, p.Hi, p.Ti * p.Hi) : null,
                        hierarchy.BaseUnitQuantity(l.LevelRoleCode),
                        new Dimensions(l.Length, l.Width, l.Height, l.LengthUnitCode),
                        new Weight(l.GrossWeight, l.NetWeight, l.WeightUnitCode)))
                    .ToList());
        }).ToList();
    }

    internal static PackHierarchy Hierarchy(
        IEnumerable<string> roles,
        IEnumerable<PackLevelContentsRow> contents,
        IEnumerable<PalletConfigRow> pallets,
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
