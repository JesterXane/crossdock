using Crossdock.Pim.Catalog;
using Crossdock.Pim.Data.Entities;
using Crossdock.Pim.Data.Seed;
using Crossdock.Pim.Domain;
using Microsoft.EntityFrameworkCore;

namespace Crossdock.Pim.Tests;

public class SeedDataTests
{
    private static IReadOnlyList<PimSeed.SeedItem> Items => PimSeed.Items;

    [Fact]
    public void There_are_20_items_five_per_vertical_with_unique_SKUs()
    {
        Assert.Equal(20, Items.Count);
        Assert.Equal(20, Items.Select(i => i.Item.Sku).Distinct().Count());
        Assert.Equal(20, Items.Select(i => i.Item.Id).Distinct().Count());

        var perVertical = Items.GroupBy(i => i.Item.Sku.Split('-')[0]).ToDictionary(g => g.Key, g => g.Count());
        Assert.Equal(new Dictionary<string, int> { ["HK"] = 5, ["MRO"] = 5, ["FB"] = 5, ["HP"] = 5 }, perVertical);
    }

    [Fact]
    public void Item_ids_are_UUIDv7_in_SKU_definition_order()
    {
        Assert.All(Items, i => Assert.Equal(7, i.Item.Id.Version));
        var ids = Items.Select(i => i.Item.Id.ToString("D").ToUpperInvariant()).ToList();
        Assert.Equal(ids.Order(StringComparer.Ordinal), ids);
    }

    [Fact]
    public void Every_item_has_a_valid_pack_hierarchy_with_exactly_one_BASE_level()
    {
        Assert.All(Items, item =>
        {
            Assert.Single(item.Levels, l => l.LevelRoleCode == LevelRoles.Base);
            Assert.Empty(Hierarchy(item).Validate(PimSeed.Rules));
        });
    }

    [Fact]
    public void The_seed_covers_every_approved_shape()
    {
        var shapes = Items.Select(item => string.Join(">", item.Levels
                .OrderBy(l => Hierarchy(item).BaseUnitQuantity(l.LevelRoleCode))
                .Select(l => l.LevelRoleCode == LevelRoles.Inner
                    ? $"INNER({item.Contents.Single(c => c.LevelRoleCode == LevelRoles.Inner).Quantity:0})"
                    : l.LevelRoleCode)))
            .ToHashSet();

        Assert.Contains("BASE>CASE>PALLET", shapes);
        Assert.Contains("BASE>INNER(100)>CASE>PALLET", shapes);
        Assert.Contains("BASE>INNER(6)>CASE>PALLET", shapes);
        Assert.Contains("BASE>CASE", shapes);
        Assert.Contains("BASE", shapes);

        var twelvePackCase = Items.Where(i => i.Contents.Any(c => c.LevelRoleCode == LevelRoles.Case && c.ContainedLevelRoleCode == LevelRoles.Base && c.Quantity == 12));
        Assert.NotEmpty(twelvePackCase);
    }

    [Fact]
    public void Dimensions_and_weights_are_positive_gross_is_at_least_net_and_weight_grows_up_the_hierarchy()
    {
        Assert.All(Items, item =>
        {
            Assert.All(item.Levels, l =>
            {
                Assert.True(l.Length > 0 && l.Width > 0 && l.Height > 0, $"{item.Item.Sku} {l.LevelRoleCode} dimensions");
                Assert.True(l.NetWeight > 0 && l.GrossWeight >= l.NetWeight, $"{item.Item.Sku} {l.LevelRoleCode} weights");
            });
            Assert.Single(item.Levels.Select(l => l.WeightUnitCode).Distinct());

            var byRole = item.Levels.ToDictionary(l => l.LevelRoleCode);
            var containment = item.Contents.Select(c => (c.LevelRoleCode, c.ContainedLevelRoleCode))
                .Concat(item.Pallets.Select(p => (p.LevelRoleCode, p.ContainedLevelRoleCode)));
            Assert.All(containment, pair => Assert.True(
                byRole[pair.LevelRoleCode].GrossWeight > byRole[pair.ContainedLevelRoleCode].GrossWeight,
                $"{item.Item.Sku}: {pair.LevelRoleCode} must weigh more than {pair.ContainedLevelRoleCode}"));
        });
    }

    [Fact]
    public void Every_level_has_a_valid_unique_GTIN_with_the_demonstration_prefix_952()
    {
        var gtins = Items.SelectMany(i => i.Gtins).ToList();

        Assert.Equal(Items.Sum(i => i.Levels.Count), gtins.Count);
        Assert.Equal(gtins.Count, gtins.Select(g => g.Gtin).Distinct().Count());
        Assert.All(gtins, g =>
        {
            Assert.Equal(g.Gtin, Gtin.Normalize(g.Gtin).Value);
            Assert.Equal("952", g.Gtin.Substring(1, 3));
        });

        Assert.All(Items, item =>
        {
            var each13 = item.Gtins.Single(g => g.LevelRoleCode == LevelRoles.Base).Gtin[1..];
            Assert.Equal('0', item.Gtins.Single(g => g.LevelRoleCode == LevelRoles.Base).Gtin[0]);
            foreach (var packaged in item.Gtins.Where(g => g.LevelRoleCode != LevelRoles.Base))
                Assert.Equal(each13[..12], packaged.Gtin[1..13]);
        });
    }

    [Fact]
    public void Package_types_are_on_every_non_BASE_level_and_never_on_BASE()
    {
        Assert.All(Items, item =>
        {
            var packaged = item.PackageTypes.Select(p => p.LevelRoleCode).Order().ToList();
            var nonBase = item.Levels.Where(l => l.LevelRoleCode != LevelRoles.Base).Select(l => l.LevelRoleCode).Order().ToList();
            Assert.Equal(nonBase, packaged);
        });
    }

    [Fact]
    public void Every_item_has_an_en_US_DEFAULT_description()
    {
        Assert.All(Items, item => Assert.Single(item.Descriptions, d => d.LocaleCode == "en-US" && d.ChannelCode == "DEFAULT"));
    }

    [Fact]
    public async Task Units_in_the_database_have_the_right_dimension_for_their_use()
    {
        await using var host = await PimTestHost.StartAsync();
        await using var scope = host.Scope();
        var dimensions = await scope.Db().UnitsOfMeasure.ToDictionaryAsync(u => u.Code, u => u.DimensionCode);
        var items = await scope.Db().Items.ToListAsync();
        var levels = await scope.Db().PackLevels.ToListAsync();

        Assert.Equal(20, items.Count);
        Assert.All(items, i => Assert.Equal("COUNT", dimensions[i.BaseUnitCode]));
        Assert.All(levels, l =>
        {
            Assert.Equal("LENGTH", dimensions[l.LengthUnitCode]);
            Assert.Equal("MASS", dimensions[l.WeightUnitCode]);
        });
    }

    [Fact]
    public async Task Every_outbound_external_code_is_also_an_inbound_mapping_to_the_same_internal_code()
    {
        await using var host = await PimTestHost.StartAsync();
        await using var scope = host.Scope();
        var db = scope.Db();

        await AssertConsistent(db.ExternalUnitCodes, db.ExternalUnitOutbound, expectedOutbound: 10);
        await AssertConsistent(db.ExternalPackageTypeCodes, db.ExternalPackageTypeOutbound, expectedOutbound: 3);
        await AssertConsistent(db.ExternalLevelRoleCodes, db.ExternalLevelRoleOutbound, expectedOutbound: 7);

        var x12Case = await db.ExternalPackageTypeCodes.SingleAsync(c => c.SchemeCode == "X12" && c.ExternalCode == "CA");
        Assert.Equal("XCS", x12Case.InternalCode);

        var gdsn = await db.ExternalLevelRoleOutbound.Where(o => o.SchemeCode == "GS1_GDSN_TIUD" && o.SchemeVersion == "3.1.39").ToDictionaryAsync(o => o.InternalCode, o => o.ExternalCode);
        Assert.Equal("MIXED_MODULE", gdsn["DISPLAY_READY_PALLET"]);
        Assert.Equal("PALLET", gdsn["PALLET"]);
        Assert.Equal(7, gdsn.Count);
    }

    [Fact]
    public async Task The_containment_rules_in_the_database_validate_every_seed_item()
    {
        await using var host = await PimTestHost.StartAsync();
        await using var scope = host.Scope();
        var db = scope.Db();

        var rules = await Data.ContainmentRulesReader.LoadAsync(db);

        Assert.Equal(7, await db.PackLevelRoles.CountAsync());
        Assert.All(Items, item => Assert.Empty(Hierarchy(item).Validate(rules)));
        Assert.Equal(["DISPLAY_READY_PALLET", "PALLET"], rules.AllowedContents(LevelRoles.TransportLoad));
        Assert.Equal(Domain.ContainmentKind.PalletConfig, rules.KindOf(LevelRoles.DisplayReadyPallet));
        Assert.Null(rules.KindOf(LevelRoles.Base));
        Assert.Equal(["BASE", "CASE", "INNER"], rules.AllowedContents(LevelRoles.Pallet));
    }

    [Fact]
    public async Task No_role_is_both_a_contents_role_and_a_pallet_config_role()
    {
        // The schema cannot express this (the two roles tables are independent); the rules are reference data changed only
        // by migrations, so the migrated data is checked here.
        await using var host = await PimTestHost.StartAsync();
        await using var scope = host.Scope();
        var db = scope.Db();

        var contents = await db.ContentsRoles.Select(r => r.LevelRoleCode).ToListAsync();
        var palletConfig = await db.PalletConfigRoles.Select(r => r.LevelRoleCode).ToListAsync();

        Assert.Equal(["CASE", "DISPLAY_SHIPPER", "INNER", "TRANSPORT_LOAD"], contents.Order(StringComparer.Ordinal));
        Assert.Equal(["DISPLAY_READY_PALLET", "PALLET"], palletConfig.Order(StringComparer.Ordinal));
        Assert.Empty(contents.Intersect(palletConfig));
        Assert.DoesNotContain(LevelRoles.Base, contents.Concat(palletConfig));
    }

    private static async Task AssertConsistent<TIn, TOut>(IQueryable<TIn> inbound, IQueryable<TOut> outbound, int expectedOutbound)
        where TIn : ExternalCodeMapping
        where TOut : ExternalCodeOutbound
    {
        var inboundMap = await inbound.ToDictionaryAsync(i => (i.SchemeCode, i.SchemeVersion, i.ExternalCode), i => i.InternalCode);
        var outboundRows = await outbound.ToListAsync();

        Assert.Equal(expectedOutbound, outboundRows.Count);
        Assert.All(outboundRows, o => Assert.Equal(o.InternalCode, inboundMap[(o.SchemeCode, o.SchemeVersion, o.ExternalCode)]));
    }

    private static PackHierarchy Hierarchy(PimSeed.SeedItem item) =>
        ItemCatalog.Hierarchy(
            item.Levels.Select(l => l.LevelRoleCode),
            item.Contents,
            item.Pallets,
            item.PackageTypes.Select(p => p.LevelRoleCode));
}
