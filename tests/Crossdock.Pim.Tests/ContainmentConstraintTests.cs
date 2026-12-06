using Crossdock.Pim.Data.Entities;
using Crossdock.Pim.Data.Seed;
using Crossdock.Pim.Domain;
using Microsoft.Data.Sqlite;
using Microsoft.EntityFrameworkCore;

namespace Crossdock.Pim.Tests;

/// <summary>
/// The database itself enforces the containment rules through foreign keys to pim_pack_level_containment_rules.
/// These tests write straight through the DbContext, bypassing the C# validation.
/// </summary>
public class ContainmentConstraintTests : IAsyncLifetime
{
    private const int SqliteForeignKeyViolation = 787; // SQLITE_CONSTRAINT_FOREIGNKEY

    // HK-1004 is each only, so new levels can be added to it freely.
    private static readonly Guid EachOnlyItem = PimSeed.ItemId(4);

    private PimTestHost _host = null!;

    public async Task InitializeAsync() => _host = await PimTestHost.StartAsync();

    public async Task DisposeAsync() => await _host.DisposeAsync();

    [Fact]
    public async Task A_contents_row_that_breaks_a_rule_is_rejected_by_a_foreign_key()
    {
        // TRANSPORT_LOAD may contain PALLET or DISPLAY_READY_PALLET, not BASE.
        var error = await SaveRejectedAsync(LevelRoles.TransportLoad, db => db.PackLevelContents.Add(new PackLevelContents
        {
            ItemId = EachOnlyItem, LevelRoleCode = LevelRoles.TransportLoad, ContainedLevelRoleCode = LevelRoles.Base, Quantity = 1000,
        }));

        Assert.Equal(SqliteForeignKeyViolation, error.SqliteExtendedErrorCode);
    }

    [Fact]
    public async Task A_pallet_config_row_that_breaks_a_rule_is_rejected_by_a_foreign_key()
    {
        // DISPLAY_READY_PALLET may contain CASE only.
        var error = await SaveRejectedAsync(LevelRoles.DisplayReadyPallet, db => db.PalletConfigs.Add(new PalletConfig
        {
            ItemId = EachOnlyItem, LevelRoleCode = LevelRoles.DisplayReadyPallet, ContainedLevelRoleCode = LevelRoles.Base, Ti = 10, Hi = 5,
        }));

        Assert.Equal(SqliteForeignKeyViolation, error.SqliteExtendedErrorCode);
    }

    [Fact]
    public async Task A_pallet_config_row_for_a_contents_role_is_rejected_by_a_foreign_key()
    {
        // TRANSPORT_LOAD holds a quantity; it has no pallet-config rules, even for a pair its contents rules allow.
        var error = await SaveRejectedAsync(LevelRoles.TransportLoad, db => db.PalletConfigs.Add(new PalletConfig
        {
            ItemId = EachOnlyItem, LevelRoleCode = LevelRoles.TransportLoad, ContainedLevelRoleCode = LevelRoles.Pallet, Ti = 2, Hi = 1,
        }), addContainedPallet: true);

        Assert.Equal(SqliteForeignKeyViolation, error.SqliteExtendedErrorCode);
    }

    [Fact]
    public async Task A_contents_row_for_a_pallet_config_role_is_rejected_by_a_foreign_key()
    {
        // PALLET is built from layers (Ti × Hi); it has no contents rules, even for a pair its pallet-config rules allow.
        var error = await SaveRejectedAsync(LevelRoles.Pallet, db => db.PackLevelContents.Add(new PackLevelContents
        {
            ItemId = EachOnlyItem, LevelRoleCode = LevelRoles.Pallet, ContainedLevelRoleCode = LevelRoles.Base, Quantity = 500,
        }));

        Assert.Equal(SqliteForeignKeyViolation, error.SqliteExtendedErrorCode);
    }

    [Fact]
    public async Task A_row_that_follows_the_rules_is_accepted()
    {
        // A pallet of loose eaches is allowed.
        await using var scope = _host.Scope("test:user");
        var db = scope.Db();
        db.PackLevels.Add(Level(LevelRoles.Pallet));
        db.PalletConfigs.Add(new PalletConfig
        {
            ItemId = EachOnlyItem, LevelRoleCode = LevelRoles.Pallet, ContainedLevelRoleCode = LevelRoles.Base, Ti = 8, Hi = 4,
        });

        await db.SaveChangesAsync();

        Assert.Equal(2, await db.PackLevels.CountAsync(l => l.ItemId == EachOnlyItem));
    }

    // Adds the level (and optionally a PALLET level for it to contain), so only the rule foreign key can fail.
    private async Task<SqliteException> SaveRejectedAsync(string role, Action<Data.PimDbContext> addRow, bool addContainedPallet = false)
    {
        await using var scope = _host.Scope("test:user");
        var db = scope.Db();
        db.PackLevels.Add(Level(role));
        if (addContainedPallet)
            db.PackLevels.Add(Level(LevelRoles.Pallet));
        addRow(db);

        var error = await Assert.ThrowsAsync<DbUpdateException>(() => db.SaveChangesAsync());
        return Assert.IsType<SqliteException>(error.InnerException);
    }

    private static PackLevel Level(string role) => new()
    {
        ItemId = EachOnlyItem,
        LevelRoleCode = role,
        Length = 48,
        Width = 40,
        Height = 50,
        LengthUnitCode = "INH",
        GrossWeight = 1000,
        NetWeight = 900,
        WeightUnitCode = "LBR",
    };
}
