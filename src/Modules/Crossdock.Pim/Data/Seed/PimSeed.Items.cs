using Crossdock.Infrastructure.Keys;
using Crossdock.Pim.Data.Entities;
using Crossdock.Pim.Domain;

namespace Crossdock.Pim.Data.Seed;

internal static partial class PimSeed
{
    // GS1 prefix 952 is reserved for demonstrations and examples, so these GTINs can never collide with real products.
    private const string GtinPrefix = "95210000";

    /// <summary>
    /// 20 fictional items, five per vertical: home and kitchen (HK), industrial MRO (MRO), packaged food and beverage (FB),
    /// health and personal care (HP). Each vertical has one of each shape:
    /// each→case→pallet, each→inner(100)→case→pallet, each→inner(6 or 12)→case→pallet, each→case, and each only.
    /// Case and pallet weights are computed from what they contain plus packaging (tare), so gross ≥ net and weight grows
    /// up the hierarchy.
    /// </summary>
    public static IReadOnlyList<SeedItem> Items { get; } =
    [
        // Home and kitchen
        Define(1, "HK-1001", "Stoneware Dinner Plate, 10.5 in, White", "INH", "LBR")
            .Each(10.5m, 10.5m, 1.1m, gross: 1.65m, net: 1.55m)
            .Case(LevelRoles.Base, 12, 11.5m, 11.5m, 13.5m, tare: 1.2m)
            .Pallet(LevelRoles.Case, ti: 12, hi: 4, 48m, 40m, 60m, tare: 45m)
            .Build(),
        Define(2, "HK-1002", "Bamboo Cooking Spoon, 12 in", "CMT", "GRM")
            .Each(30.5m, 6.0m, 1.2m, gross: 48m, net: 45m)
            .Inner(6, 31m, 13m, 4m, tare: 12m)
            .Case(LevelRoles.Inner, 4, 33m, 28m, 10m, tare: 350m)
            .Pallet(LevelRoles.Case, ti: 12, hi: 12, 120m, 100m, 135m, tare: 25000m)
            .Build(),
        Define(3, "HK-1003", "Glass Storage Jar with Lid, 1 L", "MMT", "KGM")
            .Each(110m, 110m, 160m, gross: 0.62m, net: 0.55m)
            .Case(LevelRoles.Base, 6, 345m, 230m, 170m, tare: 0.35m)
            .Build(),
        Define(4, "HK-1004", "Enameled Cast Iron Dutch Oven, 5.5 qt", "INH", "LBR")
            .Each(13.0m, 11.0m, 6.5m, gross: 14.2m, net: 13.1m)
            .Build(),
        Define(5, "HK-1005", "Paper Baking Cup, Standard Size", "CMT", "GRM")
            .Each(7.0m, 7.0m, 3.0m, gross: 1.2m, net: 1.1m)
            .Inner(100, 7.5m, 7.5m, 9m, tare: 8m)
            .Case(LevelRoles.Inner, 10, 39m, 16m, 10m, tare: 180m)
            .Pallet(LevelRoles.Case, ti: 18, hi: 10, 120m, 100m, 115m, tare: 25000m)
            .Build(),

        // Industrial MRO
        Define(6, "MRO-2001", "Hex Cap Screw, M8 x 30 mm, Zinc Plated", "MMT", "GRM")
            .Each(13m, 13m, 35m, gross: 15.8m, net: 15.8m)
            .Inner(100, 150m, 100m, 60m, tare: 20m)
            .Case(LevelRoles.Inner, 10, 320m, 210m, 130m, tare: 300m)
            .Pallet(LevelRoles.Case, ti: 16, hi: 6, 1200m, 1000m, 930m, tare: 25000m)
            .EdiText("HEX CAP SCREW M8X30 ZN")
            .Build(),
        Define(7, "MRO-2002", "Nitrile Work Gloves, Size L, Pair", "INH", "LBR")
            .Each(10m, 5m, 0.5m, gross: 0.12m, net: 0.11m)
            .Inner(12, 10.5m, 5.5m, 4m, tare: 0.05m)
            .Case(LevelRoles.Inner, 6, 17m, 11.5m, 9m, tare: 1.1m)
            .Pallet(LevelRoles.Case, ti: 9, hi: 6, 48m, 40m, 60m, tare: 45m)
            .Build(),
        Define(8, "MRO-2003", "Safety Glasses, Clear Lens, Anti-Fog", "CMT", "KGM")
            .Each(16m, 6m, 5m, gross: 0.045m, net: 0.032m)
            .Case(LevelRoles.Base, 12, 33m, 17m, 11m, tare: 0.25m)
            .Pallet(LevelRoles.Case, ti: 20, hi: 10, 120m, 100m, 125m, tare: 25m)
            .Build(),
        Define(9, "MRO-2004", "Lithium Grease Cartridge, 14 oz", "INH", "ONZ")
            .Each(9.0m, 2.0m, 2.0m, gross: 15.5m, net: 14.0m)
            .Case(LevelRoles.Base, 10, 10.5m, 9.0m, 4.5m, tare: 9.0m)
            .Build(),
        Define(10, "MRO-2005", "Adjustable Pipe Wrench, 18 in", "INH", "LBR")
            .Each(18m, 5.5m, 1.5m, gross: 5.6m, net: 5.4m)
            .Build(),

        // Packaged food and beverage
        Define(11, "FB-3001", "Sparkling Water, Lime, 12 fl oz Can", "INH", "LBR")
            .Each(2.6m, 2.6m, 4.8m, gross: 0.82m, net: 0.78m)
            .Inner(6, 8.0m, 5.4m, 4.9m, tare: 0.06m)
            .Case(LevelRoles.Inner, 4, 16.2m, 10.9m, 5.0m, tare: 0.5m)
            .Pallet(LevelRoles.Case, ti: 10, hi: 10, 48m, 40m, 56m, tare: 45m)
            .EdiText("SPARKLING WATER LIME 12OZ CAN")
            .Build(),
        Define(12, "FB-3002", "Rolled Oats, 18 oz Canister", "INH", "LBR")
            .Each(4.0m, 4.0m, 7.5m, gross: 1.25m, net: 1.125m)
            .Case(LevelRoles.Base, 12, 16.5m, 12.5m, 7.75m, tare: 1.0m)
            .Pallet(LevelRoles.Case, ti: 8, hi: 7, 48m, 40m, 60.25m, tare: 45m)
            .Build(),
        Define(13, "FB-3003", "Clover Honey Stick, 5 g", "MMT", "GRM")
            .Each(190m, 7m, 7m, gross: 5.4m, net: 5.0m)
            .Inner(100, 200m, 80m, 60m, tare: 15m)
            .Case(LevelRoles.Inner, 10, 410m, 210m, 130m, tare: 250m)
            .Pallet(LevelRoles.Case, ti: 12, hi: 8, 1200m, 1000m, 1190m, tare: 25000m)
            .Build(),
        Define(14, "FB-3004", "Extra Virgin Olive Oil, 1 L Bottle", "CMT", "KGM")
            .Each(8.5m, 8.5m, 29m, gross: 1.45m, net: 0.92m)
            .Case(LevelRoles.Base, 6, 27m, 18m, 30.5m, tare: 0.4m)
            .Build(),
        Define(15, "FB-3005", "Whole Bean Coffee, Medium Roast, 5 lb Bag", "INH", "LBR")
            .Each(10m, 6m, 15m, gross: 5.15m, net: 5.0m)
            .Build(),

        // Health and personal care
        Define(16, "HP-4001", "Adhesive Bandage, 1 x 3 in", "INH", "ONZ")
            .Each(3.0m, 1.0m, 0.05m, gross: 0.035m, net: 0.03m)
            .Inner(100, 4.5m, 3.5m, 3.0m, tare: 1.5m)
            .Case(LevelRoles.Inner, 10, 18m, 9m, 7m, tare: 12m)
            .Pallet(LevelRoles.Case, ti: 24, hi: 7, 48m, 40m, 55m, tare: 720m)
            .Build(),
        Define(17, "HP-4002", "Liquid Hand Soap, Unscented, 12 fl oz", "INH", "LBR")
            .Each(3.0m, 2.0m, 7.5m, gross: 0.85m, net: 0.78m)
            .Case(LevelRoles.Base, 12, 12.5m, 8.5m, 8.0m, tare: 0.8m)
            .Pallet(LevelRoles.Case, ti: 16, hi: 6, 48m, 40m, 54m, tare: 45m)
            .Build(),
        Define(18, "HP-4003", "Lip Balm, Original, 0.15 oz", "MMT", "GRM")
            .Each(68m, 16m, 16m, gross: 8m, net: 4.25m)
            .Inner(6, 100m, 70m, 18m, tare: 6m)
            .Case(LevelRoles.Inner, 8, 210m, 150m, 80m, tare: 120m)
            .Pallet(LevelRoles.Case, ti: 36, hi: 12, 1200m, 1000m, 1110m, tare: 25000m)
            .Build(),
        Define(19, "HP-4004", "Digital Oral Thermometer", "CMT", "GRM")
            .Each(13m, 4m, 2m, gross: 30m, net: 18m)
            .Case(LevelRoles.Base, 24, 28m, 17m, 13m, tare: 220m)
            .Build(),
        Define(20, "HP-4005", "Folding Walking Cane, Adjustable", "INH", "LBR")
            .Each(13m, 3m, 3m, gross: 1.1m, net: 0.95m)
            .Build(),
    ];

    public static Guid ItemId(int number) => UuidV7.Deterministic(IdTimestampUtc, (ulong)number);

    private static ItemBuilder Define(int number, string sku, string text, string lengthUnit, string weightUnit) =>
        new(ItemId(number), number, sku, text, lengthUnit, weightUnit);

    /// <summary>One seed item and all its rows.</summary>
    internal sealed record SeedItem(
        Item Item,
        IReadOnlyList<ItemDescription> Descriptions,
        IReadOnlyList<PackLevel> Levels,
        IReadOnlyList<PackLevelPackageType> PackageTypes,
        IReadOnlyList<PackLevelContents> Contents,
        IReadOnlyList<PalletConfig> Pallets,
        IReadOnlyList<PackLevelGtin> Gtins);

    private sealed class ItemBuilder(Guid id, int number, string sku, string text, string lengthUnit, string weightUnit)
    {
        private readonly List<ItemDescription> _descriptions =
            [new() { ItemId = id, LocaleCode = EnUs, ChannelCode = DefaultChannel, Text = text }];
        private readonly List<PackLevel> _levels = [];
        private readonly List<PackLevelPackageType> _packageTypes = [];
        private readonly List<PackLevelContents> _contents = [];
        private readonly List<PalletConfig> _pallets = [];
        private readonly List<PackLevelGtin> _gtins = [];
        private readonly string _baseGtin13 = Gtin.WithCheckDigit(GtinPrefix + number.ToString("D4"));

        public ItemBuilder Each(decimal length, decimal width, decimal height, decimal gross, decimal net)
        {
            _levels.Add(Level(LevelRoles.Base, length, width, height, gross, net));
            _gtins.Add(new PackLevelGtin { ItemId = id, LevelRoleCode = LevelRoles.Base, Gtin = _baseGtin13.PadLeft(Gtin.Length, '0') });
            return this;
        }

        public ItemBuilder Inner(int eaches, decimal length, decimal width, decimal height, decimal tare) =>
            Packed(LevelRoles.Inner, "XPK", 1, LevelRoles.Base, eaches, length, width, height, tare);

        public ItemBuilder Case(string contains, int quantity, decimal length, decimal width, decimal height, decimal tare) =>
            Packed(LevelRoles.Case, "XCS", 2, contains, quantity, length, width, height, tare);

        public ItemBuilder Pallet(string contains, int ti, int hi, decimal length, decimal width, decimal height, decimal tare)
        {
            var contained = Find(contains);
            _levels.Add(Level(LevelRoles.Pallet, length, width, height, ti * hi * contained.GrossWeight + tare, ti * hi * contained.NetWeight));
            _packageTypes.Add(new PackLevelPackageType { ItemId = id, LevelRoleCode = LevelRoles.Pallet, PackageTypeCode = "XPX" });
            _pallets.Add(new PalletConfig { ItemId = id, LevelRoleCode = LevelRoles.Pallet, ContainedLevelRoleCode = contains, Ti = ti, Hi = hi });
            AddGtin(LevelRoles.Pallet, 3);
            return this;
        }

        public ItemBuilder EdiText(string ediText)
        {
            _descriptions.Add(new ItemDescription { ItemId = id, LocaleCode = EnUs, ChannelCode = EdiChannel, Text = ediText });
            return this;
        }

        public SeedItem Build() => new(
            new Item { Id = id, Sku = sku, BaseUnitCode = "EA" },
            _descriptions, _levels, _packageTypes, _contents, _pallets, _gtins);

        private ItemBuilder Packed(
            string role, string packageType, int gtinIndicator, string contains, decimal quantity,
            decimal length, decimal width, decimal height, decimal tare)
        {
            var contained = Find(contains);
            _levels.Add(Level(role, length, width, height, quantity * contained.GrossWeight + tare, quantity * contained.NetWeight));
            _packageTypes.Add(new PackLevelPackageType { ItemId = id, LevelRoleCode = role, PackageTypeCode = packageType });
            _contents.Add(new PackLevelContents { ItemId = id, LevelRoleCode = role, ContainedLevelRoleCode = contains, Quantity = quantity });
            AddGtin(role, gtinIndicator);
            return this;
        }

        private void AddGtin(string role, int indicator) =>
            _gtins.Add(new PackLevelGtin { ItemId = id, LevelRoleCode = role, Gtin = Gtin.ForPackagingLevel(indicator, _baseGtin13) });

        private PackLevel Find(string role) => _levels.Single(l => l.LevelRoleCode == role);

        private PackLevel Level(string role, decimal length, decimal width, decimal height, decimal gross, decimal net) => new()
        {
            ItemId = id,
            LevelRoleCode = role,
            Length = length,
            Width = width,
            Height = height,
            LengthUnitCode = lengthUnit,
            GrossWeight = gross,
            NetWeight = net,
            WeightUnitCode = weightUnit,
        };
    }
}
