using Crossdock.Infrastructure.ChangeLog;
using Crossdock.Infrastructure.Keys;
using Crossdock.Infrastructure.Normalization;
using Crossdock.Pim.Data.Entities;
using Crossdock.Pim.Data.Seed;
using Microsoft.EntityFrameworkCore;
using Microsoft.EntityFrameworkCore.Metadata.Builders;

namespace Crossdock.Pim.Data;

/// <summary>
/// The PIM module's database. Every table is prefixed pim_, every table is in BCNF (functional dependencies are
/// declared below and checked by the global normalization test), and no column is nullable.
/// </summary>
internal sealed class PimDbContext(DbContextOptions<PimDbContext> options) : ChangeLoggedDbContext(options)
{
    public const string Prefix = "pim_";
    public const string MigrationsHistoryTable = "pim___EFMigrationsHistory";

    public override string TablePrefix => Prefix;

    public DbSet<MeasureDimension> MeasureDimensions => Set<MeasureDimension>();
    public DbSet<UnitOfMeasure> UnitsOfMeasure => Set<UnitOfMeasure>();
    public DbSet<PackageType> PackageTypes => Set<PackageType>();
    public DbSet<PackLevelRole> PackLevelRoles => Set<PackLevelRole>();
    public DbSet<ContentsRole> ContentsRoles => Set<ContentsRole>();
    public DbSet<PalletConfigRole> PalletConfigRoles => Set<PalletConfigRole>();
    public DbSet<ContentsRule> ContentsRules => Set<ContentsRule>();
    public DbSet<PalletConfigRule> PalletConfigRules => Set<PalletConfigRule>();
    public DbSet<CodeScheme> CodeSchemes => Set<CodeScheme>();
    public DbSet<ExternalUnitCode> ExternalUnitCodes => Set<ExternalUnitCode>();
    public DbSet<ExternalUnitOutbound> ExternalUnitOutbound => Set<ExternalUnitOutbound>();
    public DbSet<ExternalPackageTypeCode> ExternalPackageTypeCodes => Set<ExternalPackageTypeCode>();
    public DbSet<ExternalPackageTypeOutbound> ExternalPackageTypeOutbound => Set<ExternalPackageTypeOutbound>();
    public DbSet<ExternalLevelRoleCode> ExternalLevelRoleCodes => Set<ExternalLevelRoleCode>();
    public DbSet<ExternalLevelRoleOutbound> ExternalLevelRoleOutbound => Set<ExternalLevelRoleOutbound>();
    public DbSet<Locale> Locales => Set<Locale>();
    public DbSet<Channel> Channels => Set<Channel>();
    public DbSet<Item> Items => Set<Item>();
    public DbSet<ItemDescription> ItemDescriptions => Set<ItemDescription>();
    public DbSet<PackLevel> PackLevels => Set<PackLevel>();
    public DbSet<PackLevelPackageType> PackLevelPackageTypes => Set<PackLevelPackageType>();
    public DbSet<PackLevelContents> PackLevelContents => Set<PackLevelContents>();
    public DbSet<PalletConfig> PalletConfigs => Set<PalletConfig>();
    public DbSet<PackLevelGtin> PackLevelGtins => Set<PackLevelGtin>();

    protected override void OnModelCreating(ModelBuilder modelBuilder)
    {
        base.OnModelCreating(modelBuilder);

        ConfigureReferenceData(modelBuilder);
        ConfigureExternalCodes(modelBuilder);
        ConfigureItems(modelBuilder);

        // Seed rows are inserted by the migration, which is their record; the change log starts with the first SaveChanges.
        PimSeed.Apply(modelBuilder);
    }

    private static void ConfigureReferenceData(ModelBuilder modelBuilder)
    {
        CodeTable<MeasureDimension>(modelBuilder, "measure_dimensions", e => e.Code, e => e.Name);
        CodeTable<PackageType>(modelBuilder, "package_types", e => e.Code, e => e.Name);
        CodeTable<PackLevelRole>(modelBuilder, "pack_level_roles", e => e.Code, e => e.Name)
            .HasQueryPath("by-code", e => e.Code);
        CodeTable<CodeScheme>(modelBuilder, "code_schemes", e => e.Code, e => e.Name);

        // Which role may contain which (data, not code), split by kind: a role is either a contents role or a pallet-config
        // role, and each allowed pair is a row in the rules table of that kind. Item rows reference the rules by foreign key.
        modelBuilder.Entity<ContentsRole>(b =>
        {
            b.ToTable(Prefix + "contents_roles");
            b.HasKey(e => e.LevelRoleCode);
            b.HasOne<PackLevelRole>().WithOne().HasForeignKey<ContentsRole>(e => e.LevelRoleCode).OnDelete(DeleteBehavior.Restrict);
        });

        modelBuilder.Entity<PalletConfigRole>(b =>
        {
            b.ToTable(Prefix + "pallet_config_roles");
            b.HasKey(e => e.LevelRoleCode);
            b.HasOne<PackLevelRole>().WithOne().HasForeignKey<PalletConfigRole>(e => e.LevelRoleCode).OnDelete(DeleteBehavior.Restrict);
        });

        modelBuilder.Entity<ContentsRule>(b =>
        {
            b.ToTable(Prefix + "contents_rules");
            b.HasKey(e => new { e.LevelRoleCode, e.ContainedLevelRoleCode });
            b.HasOne<ContentsRole>().WithMany().HasForeignKey(e => e.LevelRoleCode).OnDelete(DeleteBehavior.Restrict);
            b.HasOne<PackLevelRole>().WithMany().HasForeignKey(e => e.ContainedLevelRoleCode).OnDelete(DeleteBehavior.Restrict);
            b.HasQueryPath("by-role", e => e.LevelRoleCode);
        });

        modelBuilder.Entity<PalletConfigRule>(b =>
        {
            b.ToTable(Prefix + "pallet_config_rules");
            b.HasKey(e => new { e.LevelRoleCode, e.ContainedLevelRoleCode });
            b.HasOne<PalletConfigRole>().WithMany().HasForeignKey(e => e.LevelRoleCode).OnDelete(DeleteBehavior.Restrict);
            b.HasOne<PackLevelRole>().WithMany().HasForeignKey(e => e.ContainedLevelRoleCode).OnDelete(DeleteBehavior.Restrict);
            b.HasQueryPath("by-role", e => e.LevelRoleCode);
        });

        CodeTable<Locale>(modelBuilder, "locales", e => e.Code, e => e.Name);
        CodeTable<Channel>(modelBuilder, "channels", e => e.Code, e => e.Name);

        var units = CodeTable<UnitOfMeasure>(modelBuilder, "units_of_measure", e => e.Code, e => new { e.Name, e.DimensionCode });
        units.HasOne<MeasureDimension>().WithMany().HasForeignKey(e => e.DimensionCode).OnDelete(DeleteBehavior.Restrict);
    }

    private static EntityTypeBuilder<T> CodeTable<T>(
        ModelBuilder modelBuilder,
        string table,
        System.Linq.Expressions.Expression<Func<T, object?>> key,
        System.Linq.Expressions.Expression<Func<T, object?>> dependents)
        where T : class
    {
        var b = modelBuilder.Entity<T>();
        b.ToTable(Prefix + table);
        b.HasKey(key!);
        b.HasFunctionalDependency(key, dependents);
        return b;
    }

    private static void ConfigureExternalCodes(ModelBuilder modelBuilder)
    {
        ExternalCodes<ExternalUnitCode, ExternalUnitOutbound, UnitOfMeasure>(modelBuilder, "unit", u => u.Code);
        ExternalCodes<ExternalPackageTypeCode, ExternalPackageTypeOutbound, PackageType>(modelBuilder, "package_type", p => p.Code);
        ExternalCodes<ExternalLevelRoleCode, ExternalLevelRoleOutbound, PackLevelRole>(modelBuilder, "level_role", r => r.Code);
    }

    // Inbound: (SchemeCode, SchemeVersion, ExternalCode) → InternalCode, many to one.
    // Outbound: (SchemeCode, SchemeVersion, InternalCode) → ExternalCode, one to one; the external code must also be an inbound mapping.
    private static void ExternalCodes<TInbound, TOutbound, TInternal>(
        ModelBuilder modelBuilder, string kind, System.Linq.Expressions.Expression<Func<TInternal, object?>> internalKey)
        where TInbound : ExternalCodeMapping
        where TOutbound : ExternalCodeOutbound
        where TInternal : class
    {
        modelBuilder.Entity<TInbound>(b =>
        {
            b.ToTable($"{Prefix}external_{kind}_codes");
            b.HasKey(e => new { e.SchemeCode, e.SchemeVersion, e.ExternalCode });
            b.HasOne<CodeScheme>().WithMany().HasForeignKey(e => e.SchemeCode).OnDelete(DeleteBehavior.Restrict);
            b.HasOne<TInternal>().WithMany().HasForeignKey(e => e.InternalCode).HasPrincipalKey(internalKey!).OnDelete(DeleteBehavior.Restrict);
            b.HasFunctionalDependency(e => new { e.SchemeCode, e.SchemeVersion, e.ExternalCode }, e => e.InternalCode);
            b.HasQueryPath("translate-inbound", e => new { e.SchemeCode, e.SchemeVersion, e.ExternalCode });
        });

        modelBuilder.Entity<TOutbound>(b =>
        {
            b.ToTable($"{Prefix}external_{kind}_outbound");
            b.HasKey(e => new { e.SchemeCode, e.SchemeVersion, e.InternalCode });
            b.HasIndex(e => new { e.SchemeCode, e.SchemeVersion, e.ExternalCode }).IsUnique();
            b.HasOne<CodeScheme>().WithMany().HasForeignKey(e => e.SchemeCode).OnDelete(DeleteBehavior.Restrict);
            b.HasOne<TInternal>().WithMany().HasForeignKey(e => e.InternalCode).HasPrincipalKey(internalKey!).OnDelete(DeleteBehavior.Restrict);
            b.HasOne<TInbound>().WithMany()
                .HasForeignKey(e => new { e.SchemeCode, e.SchemeVersion, e.ExternalCode })
                .OnDelete(DeleteBehavior.Restrict);
            b.HasFunctionalDependency(e => new { e.SchemeCode, e.SchemeVersion, e.InternalCode }, e => e.ExternalCode);
            b.HasFunctionalDependency(e => new { e.SchemeCode, e.SchemeVersion, e.ExternalCode }, e => e.InternalCode);
            b.HasQueryPath("translate-outbound", e => new { e.SchemeCode, e.SchemeVersion, e.InternalCode });
        });
    }

    private static void ConfigureItems(ModelBuilder modelBuilder)
    {
        modelBuilder.Entity<Item>(b =>
        {
            b.ToTable(Prefix + "items");
            b.HasKey(e => e.Id);
            b.Property(e => e.Id).HasUuidV7Generation();
            b.HasIndex(e => e.Sku).IsUnique();
            b.HasOne<UnitOfMeasure>().WithMany().HasForeignKey(e => e.BaseUnitCode).OnDelete(DeleteBehavior.Restrict);
            b.HasBusinessKey(e => e.Sku);
            b.HasFunctionalDependency(e => e.Id, e => new { e.Sku, e.BaseUnitCode });
            b.HasFunctionalDependency(e => e.Sku, e => new { e.Id, e.BaseUnitCode });
            b.HasQueryPath("by-id", e => e.Id);
            b.HasQueryPath("by-sku", e => e.Sku);
        });

        modelBuilder.Entity<ItemDescription>(b =>
        {
            b.ToTable(Prefix + "item_descriptions");
            b.HasKey(e => new { e.ItemId, e.LocaleCode, e.ChannelCode });
            b.HasOne<Item>().WithMany().HasForeignKey(e => e.ItemId).OnDelete(DeleteBehavior.Cascade);
            b.HasOne<Locale>().WithMany().HasForeignKey(e => e.LocaleCode).OnDelete(DeleteBehavior.Restrict);
            b.HasOne<Channel>().WithMany().HasForeignKey(e => e.ChannelCode).OnDelete(DeleteBehavior.Restrict);
            b.HasFunctionalDependency(e => new { e.ItemId, e.LocaleCode, e.ChannelCode }, e => e.Text);
            b.HasQueryPath("by-item", e => e.ItemId);
        });

        modelBuilder.Entity<PackLevel>(b =>
        {
            b.ToTable(Prefix + "pack_levels");
            b.HasKey(e => new { e.ItemId, e.LevelRoleCode });
            b.HasOne<Item>().WithMany().HasForeignKey(e => e.ItemId).OnDelete(DeleteBehavior.Cascade);
            b.HasOne<PackLevelRole>().WithMany().HasForeignKey(e => e.LevelRoleCode).OnDelete(DeleteBehavior.Restrict);
            b.HasOne<UnitOfMeasure>().WithMany().HasForeignKey(e => e.LengthUnitCode).OnDelete(DeleteBehavior.Restrict);
            b.HasOne<UnitOfMeasure>().WithMany().HasForeignKey(e => e.WeightUnitCode).OnDelete(DeleteBehavior.Restrict);
            b.HasFunctionalDependency(
                e => new { e.ItemId, e.LevelRoleCode },
                e => new { e.Length, e.Width, e.Height, e.LengthUnitCode, e.GrossWeight, e.NetWeight, e.WeightUnitCode });
            b.HasQueryPath("by-item", e => e.ItemId);
        });

        modelBuilder.Entity<PackLevelPackageType>(b =>
        {
            b.ToTable(Prefix + "pack_level_package_types");
            b.HasKey(e => new { e.ItemId, e.LevelRoleCode });
            b.HasOne<PackLevel>().WithOne().HasForeignKey<PackLevelPackageType>(e => new { e.ItemId, e.LevelRoleCode }).OnDelete(DeleteBehavior.Cascade);
            b.HasOne<PackageType>().WithMany().HasForeignKey(e => e.PackageTypeCode).OnDelete(DeleteBehavior.Restrict);
            b.HasFunctionalDependency(e => new { e.ItemId, e.LevelRoleCode }, e => e.PackageTypeCode);
            b.HasQueryPath("by-item", e => e.ItemId);
        });

        modelBuilder.Entity<PackLevelContents>(b =>
        {
            b.ToTable(Prefix + "pack_level_contents");
            b.HasKey(e => new { e.ItemId, e.LevelRoleCode });
            b.HasOne<PackLevel>().WithOne().HasForeignKey<PackLevelContents>(e => new { e.ItemId, e.LevelRoleCode }).OnDelete(DeleteBehavior.Cascade);
            b.HasOne<PackLevel>().WithMany().HasForeignKey(e => new { e.ItemId, e.ContainedLevelRoleCode }).OnDelete(DeleteBehavior.NoAction);
            // The database enforces the containment rules: (role, contained role) must be an allowed pair of this kind. Constraint only, no trigger.
            b.HasOne<ContentsRule>().WithMany().HasForeignKey(e => new { e.LevelRoleCode, e.ContainedLevelRoleCode }).OnDelete(DeleteBehavior.Restrict);
            b.HasFunctionalDependency(e => new { e.ItemId, e.LevelRoleCode }, e => new { e.ContainedLevelRoleCode, e.Quantity });
            b.HasQueryPath("by-item", e => e.ItemId);
        });

        modelBuilder.Entity<PalletConfig>(b =>
        {
            b.ToTable(Prefix + "pallet_configs", t =>
            {
                t.HasCheckConstraint("CK_pim_pallet_configs_Ti", "\"Ti\" > 0");
                t.HasCheckConstraint("CK_pim_pallet_configs_Hi", "\"Hi\" > 0");
            });
            b.HasKey(e => new { e.ItemId, e.LevelRoleCode });
            b.HasOne<PackLevel>().WithOne().HasForeignKey<PalletConfig>(e => new { e.ItemId, e.LevelRoleCode }).OnDelete(DeleteBehavior.Cascade);
            b.HasOne<PackLevel>().WithMany().HasForeignKey(e => new { e.ItemId, e.ContainedLevelRoleCode }).OnDelete(DeleteBehavior.NoAction);
            // The database enforces the containment rules: (role, contained role) must be an allowed pair of this kind. Constraint only, no trigger.
            b.HasOne<PalletConfigRule>().WithMany().HasForeignKey(e => new { e.LevelRoleCode, e.ContainedLevelRoleCode }).OnDelete(DeleteBehavior.Restrict);
            b.HasFunctionalDependency(e => new { e.ItemId, e.LevelRoleCode }, e => new { e.ContainedLevelRoleCode, e.Ti, e.Hi });
            b.HasQueryPath("by-item", e => e.ItemId);
        });

        modelBuilder.Entity<PackLevelGtin>(b =>
        {
            b.ToTable(Prefix + "pack_level_gtins", t => t.HasCheckConstraint("CK_pim_pack_level_gtins_Gtin", "length(\"Gtin\") = 14"));
            b.HasKey(e => new { e.ItemId, e.LevelRoleCode });
            b.Property(e => e.Gtin).HasMaxLength(14).IsFixedLength();
            b.HasIndex(e => e.Gtin).IsUnique();
            b.HasOne<PackLevel>().WithOne().HasForeignKey<PackLevelGtin>(e => new { e.ItemId, e.LevelRoleCode }).OnDelete(DeleteBehavior.Cascade);
            b.HasBusinessKey(e => e.Gtin);
            b.HasFunctionalDependency(e => new { e.ItemId, e.LevelRoleCode }, e => e.Gtin);
            b.HasFunctionalDependency(e => e.Gtin, e => new { e.ItemId, e.LevelRoleCode });
            b.HasQueryPath("by-item", e => e.ItemId);
            b.HasQueryPath("by-gtin", e => e.Gtin);
        });
    }
}
