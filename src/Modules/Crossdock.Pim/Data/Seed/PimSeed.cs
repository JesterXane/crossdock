using Crossdock.Infrastructure.Keys;
using Crossdock.Pim.Data.Entities;
using Crossdock.Pim.Domain;
using Microsoft.EntityFrameworkCore;

namespace Crossdock.Pim.Data.Seed;

/// <summary>
/// Reference data and the 20 demo items, inserted by the migration (HasData). Every value is fixed, so the migration
/// is the same on every build. The committed migration is the record of the seed; the change log (rule 7) covers every
/// change made by the running app, from startup on.
/// </summary>
internal static partial class PimSeed
{
    // Timestamp inside the seed items' fixed UUIDv7 ids.
    private static DateTime IdTimestampUtc => new(2026, 12, 5, 0, 0, 0, DateTimeKind.Utc);

    public const string X12 = "X12";
    public const string X12Version = "005010";
    public const string Gs1Gdsn = "GS1_GDSN_TIUD";
    public const string Gs1GdsnVersion = "3.1.39";
    public const string EnUs = "en-US";
    public const string DefaultChannel = "DEFAULT";

    /// <summary>Roles whose levels hold a quantity of one contained level.</summary>
    public static IReadOnlyList<string> ContentsRoles { get; } =
        [LevelRoles.Inner, LevelRoles.Case, LevelRoles.DisplayShipper, LevelRoles.TransportLoad];

    /// <summary>Roles whose levels hold Ti × Hi of one contained level.</summary>
    public static IReadOnlyList<string> PalletConfigRoles { get; } = [LevelRoles.Pallet, LevelRoles.DisplayReadyPallet];

    /// <summary>What a contents role may directly contain, following the GS1 trade item unit descriptor definitions.</summary>
    public static IReadOnlyList<(string Role, string ContainedRole)> ContentsRules { get; } =
    [
        (LevelRoles.Inner, LevelRoles.Base),
        (LevelRoles.Case, LevelRoles.Base),
        (LevelRoles.Case, LevelRoles.Inner),
        (LevelRoles.DisplayShipper, LevelRoles.Base),
        (LevelRoles.DisplayShipper, LevelRoles.Case),
        (LevelRoles.TransportLoad, LevelRoles.Pallet),
        (LevelRoles.TransportLoad, LevelRoles.DisplayReadyPallet),
    ];

    /// <summary>What a pallet-config role may be built from. Pallets of inner packs or loose eaches are common for bulk goods.</summary>
    public static IReadOnlyList<(string Role, string ContainedRole)> PalletConfigRules { get; } =
    [
        (LevelRoles.Pallet, LevelRoles.Base),
        (LevelRoles.Pallet, LevelRoles.Inner),
        (LevelRoles.Pallet, LevelRoles.Case),
        (LevelRoles.DisplayReadyPallet, LevelRoles.Case),
    ];

    /// <summary>The seeded containment rules as a domain object.</summary>
    public static ContainmentRules Rules => new(ContentsRoles, ContentsRules, PalletConfigRoles, PalletConfigRules);
    public const string EdiChannel = "EDI";

    public static void Apply(ModelBuilder modelBuilder)
    {
        modelBuilder.Entity<MeasureDimension>().HasData(
            new MeasureDimension { Code = "COUNT", Name = "Count" },
            new MeasureDimension { Code = "MASS", Name = "Mass" },
            new MeasureDimension { Code = "LENGTH", Name = "Length" });

        // UN/CEFACT Recommendation 20 codes and names.
        modelBuilder.Entity<UnitOfMeasure>().HasData(
            Unit("EA", "each", "COUNT"),
            Unit("KGM", "kilogram", "MASS"),
            Unit("GRM", "gram", "MASS"),
            Unit("LBR", "pound", "MASS"),
            Unit("ONZ", "ounce (avoirdupois)", "MASS"),
            Unit("MMT", "millimetre", "LENGTH"),
            Unit("CMT", "centimetre", "LENGTH"),
            Unit("MTR", "metre", "LENGTH"),
            Unit("INH", "inch", "LENGTH"),
            Unit("FOT", "foot", "LENGTH"));

        // UN/CEFACT Recommendation 21 codes and names. Rec 20 package codes (CS, PF, PK) are deleted in favor of these.
        modelBuilder.Entity<PackageType>().HasData(
            new PackageType { Code = "XPK", Name = "Package" },
            new PackageType { Code = "XCS", Name = "Case" },
            new PackageType { Code = "XPX", Name = "Pallet" });

        modelBuilder.Entity<PackLevelRole>().HasData(
            new PackLevelRole { Code = LevelRoles.Base, Name = "Base unit or each" },
            new PackLevelRole { Code = LevelRoles.Inner, Name = "Inner pack" },
            new PackLevelRole { Code = LevelRoles.Case, Name = "Case" },
            new PackLevelRole { Code = LevelRoles.Pallet, Name = "Pallet" },
            new PackLevelRole { Code = LevelRoles.DisplayShipper, Name = "Display shipper" },
            new PackLevelRole { Code = LevelRoles.DisplayReadyPallet, Name = "Display ready pallet" },
            new PackLevelRole { Code = LevelRoles.TransportLoad, Name = "Transport load" });

        modelBuilder.Entity<ContentsRole>().HasData(ContentsRoles.Select(r => new ContentsRole { LevelRoleCode = r }));
        modelBuilder.Entity<PalletConfigRole>().HasData(PalletConfigRoles.Select(r => new PalletConfigRole { LevelRoleCode = r }));
        modelBuilder.Entity<ContentsRule>().HasData(ContentsRules.Select(r => new ContentsRule { LevelRoleCode = r.Role, ContainedLevelRoleCode = r.ContainedRole }));
        modelBuilder.Entity<PalletConfigRule>().HasData(PalletConfigRules.Select(r => new PalletConfigRule { LevelRoleCode = r.Role, ContainedLevelRoleCode = r.ContainedRole }));

        modelBuilder.Entity<CodeScheme>().HasData(
            new CodeScheme { Code = X12, Name = "ASC X12 unit or basis for measurement code (element 355)" },
            new CodeScheme { Code = Gs1Gdsn, Name = "GS1 GDSN trade item unit descriptor code" });

        modelBuilder.Entity<Locale>().HasData(new Locale { Code = EnUs, Name = "English (United States)" });

        modelBuilder.Entity<Channel>().HasData(
            new Channel { Code = DefaultChannel, Name = "Default" },
            new Channel { Code = EdiChannel, Name = "EDI documents" });

        // X12 element 355, version 005010.
        (string External, string Internal)[] x12Units =
            [("EA", "EA"), ("KG", "KGM"), ("GR", "GRM"), ("LB", "LBR"), ("OZ", "ONZ"), ("MM", "MMT"), ("CM", "CMT"), ("MR", "MTR"), ("IN", "INH"), ("FT", "FOT")];
        modelBuilder.Entity<ExternalUnitCode>().HasData(x12Units.Select(m => Inbound<ExternalUnitCode>(X12, X12Version, m.External, m.Internal)));
        modelBuilder.Entity<ExternalUnitOutbound>().HasData(x12Units.Select(m => Outbound<ExternalUnitOutbound>(X12, X12Version, m.External, m.Internal)));

        // X12 355 also codes packages: CA Case, IG Inner Package (005010 and later), PL Pallet/Unit Load. CS is Cassette, not case.
        (string External, string Internal)[] x12Packages = [("CA", "XCS"), ("IG", "XPK"), ("PL", "XPX")];
        modelBuilder.Entity<ExternalPackageTypeCode>().HasData(x12Packages.Select(m => Inbound<ExternalPackageTypeCode>(X12, X12Version, m.External, m.Internal)));
        modelBuilder.Entity<ExternalPackageTypeOutbound>().HasData(x12Packages.Select(m => Outbound<ExternalPackageTypeOutbound>(X12, X12Version, m.External, m.Internal)));

        // GS1 GDSN TradeItemUnitDescriptorCode, GDSN and Shared Code Lists release 3.1.39 (2026-10-05). All 7 values are CURRENT.
        // MIXED_MODULE is named "Display Ready Pallet" by GS1.
        (string External, string Internal)[] gdsnRoles =
        [
            ("BASE_UNIT_OR_EACH", LevelRoles.Base),
            ("PACK_OR_INNER_PACK", LevelRoles.Inner),
            ("CASE", LevelRoles.Case),
            ("PALLET", LevelRoles.Pallet),
            ("DISPLAY_SHIPPER", LevelRoles.DisplayShipper),
            ("MIXED_MODULE", LevelRoles.DisplayReadyPallet),
            ("TRANSPORT_LOAD", LevelRoles.TransportLoad),
        ];
        modelBuilder.Entity<ExternalLevelRoleCode>().HasData(gdsnRoles.Select(m => Inbound<ExternalLevelRoleCode>(Gs1Gdsn, Gs1GdsnVersion, m.External, m.Internal)));
        modelBuilder.Entity<ExternalLevelRoleOutbound>().HasData(gdsnRoles.Select(m => Outbound<ExternalLevelRoleOutbound>(Gs1Gdsn, Gs1GdsnVersion, m.External, m.Internal)));

        var items = Items;
        modelBuilder.Entity<Item>().HasData(items.Select(i => i.Item));
        modelBuilder.Entity<ItemDescription>().HasData(items.SelectMany(i => i.Descriptions));
        modelBuilder.Entity<PackLevel>().HasData(items.SelectMany(i => i.Levels));
        modelBuilder.Entity<PackLevelPackageType>().HasData(items.SelectMany(i => i.PackageTypes));
        modelBuilder.Entity<PackLevelContents>().HasData(items.SelectMany(i => i.Contents));
        modelBuilder.Entity<PalletConfig>().HasData(items.SelectMany(i => i.Pallets));
        modelBuilder.Entity<PackLevelGtin>().HasData(items.SelectMany(i => i.Gtins));
    }

    private static UnitOfMeasure Unit(string code, string name, string dimension) =>
        new() { Code = code, Name = name, DimensionCode = dimension };

    private static T Inbound<T>(string scheme, string version, string external, string @internal)
        where T : ExternalCodeMapping, new() =>
        new() { SchemeCode = scheme, SchemeVersion = version, ExternalCode = external, InternalCode = @internal };

    private static T Outbound<T>(string scheme, string version, string external, string @internal)
        where T : ExternalCodeOutbound, new() =>
        new() { SchemeCode = scheme, SchemeVersion = version, ExternalCode = external, InternalCode = @internal };
}
