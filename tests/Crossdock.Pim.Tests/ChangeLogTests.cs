using Crossdock.Infrastructure.ChangeLog;
using Crossdock.Pim.Data;
using Crossdock.Pim.Data.Entities;
using Crossdock.Pim.Data.Seed;
using Microsoft.EntityFrameworkCore;

namespace Crossdock.Pim.Tests;

public class ChangeLogTests : IAsyncLifetime
{
    private const string Actor = "test:user";
    private PimTestHost _host = null!;

    public async Task InitializeAsync() => _host = await PimTestHost.StartAsync();

    public async Task DisposeAsync() => await _host.DisposeAsync();

    [Fact]
    public async Task An_insert_records_the_table_key_every_column_and_who_when_why()
    {
        var item = new Item { Id = Guid.CreateVersion7(), Sku = "TEST-INSERT", BaseUnitCode = "EA" };
        await using (var scope = _host.Scope(Actor, "corr-insert"))
        {
            scope.Db().Items.Add(item);
            await scope.Db().SaveChangesAsync();
        }

        var log = await ReadLogAsync();
        var set = Assert.Single(log.Sets);
        Assert.Equal(Actor, set.Actor);
        Assert.Equal("corr-insert", set.CorrelationId);
        Assert.True(set.OccurredAtUtc > DateTime.UtcNow.AddMinutes(-5));

        var change = Assert.Single(log.Changes);
        Assert.Equal(("pim_items", ChangeOperations.Insert), (change.TableName, change.Operation));
        Assert.Equal(item.Id.ToString("D"), Assert.Single(log.Keys, k => k.KeyColumn == "Id").KeyValue);
        Assert.Equal(["BaseUnitCode", "Id", "Sku"], log.Columns.Select(c => c.Column).Order());
        Assert.Equal("TEST-INSERT", log.NewValues.Single(v => v.Column == "Sku").NewValue);
        Assert.Empty(log.OldValues);
    }

    [Fact]
    public async Task An_update_records_only_the_changed_column_with_old_and_new_values()
    {
        await using (var scope = _host.Scope(Actor))
        {
            var level = await scope.Db().PackLevels.SingleAsync(l => l.ItemId == PimSeed.ItemId(1) && l.LevelRoleCode == "BASE");
            level.GrossWeight = 1.70m;
            await scope.Db().SaveChangesAsync();
        }

        var log = await ReadLogAsync();
        var change = Assert.Single(log.Changes);
        Assert.Equal(("pim_pack_levels", ChangeOperations.Update), (change.TableName, change.Operation));
        Assert.Equal(["ItemId", "LevelRoleCode"], log.Keys.Select(k => k.KeyColumn).Order());
        Assert.Equal("GrossWeight", Assert.Single(log.Columns).Column);
        Assert.Equal("1.65", Assert.Single(log.OldValues).OldValue);
        Assert.Equal("1.70", Assert.Single(log.NewValues).NewValue);
    }

    [Fact]
    public async Task A_delete_records_every_old_value_and_no_new_values()
    {
        await using (var scope = _host.Scope(Actor))
        {
            var description = await scope.Db().ItemDescriptions.SingleAsync(d => d.ItemId == PimSeed.ItemId(4));
            scope.Db().ItemDescriptions.Remove(description);
            await scope.Db().SaveChangesAsync();
        }

        var log = await ReadLogAsync();
        var change = Assert.Single(log.Changes);
        Assert.Equal(("pim_item_descriptions", ChangeOperations.Delete), (change.TableName, change.Operation));
        Assert.Equal(3, log.Keys.Count);
        Assert.Equal(["ChannelCode", "ItemId", "LocaleCode", "Text"], log.OldValues.Select(v => v.Column).Order());
        Assert.Equal("Enameled Cast Iron Dutch Oven, 5.5 qt", log.OldValues.Single(v => v.Column == "Text").OldValue);
        Assert.Empty(log.NewValues);
    }

    [Fact]
    public async Task A_failed_save_leaves_no_change_log_rows_and_a_retry_logs_once()
    {
        await using (var scope = _host.Scope(Actor))
        {
            var db = scope.Db();
            var duplicate = new Item { Id = Guid.CreateVersion7(), Sku = "HK-1001", BaseUnitCode = "EA" };
            db.Items.Add(duplicate);

            await Assert.ThrowsAsync<DbUpdateException>(() => db.SaveChangesAsync());
            Assert.Empty((await ReadLogAsync()).Sets);

            duplicate.Sku = "TEST-RETRY";
            await db.SaveChangesAsync();
        }

        var log = await ReadLogAsync();
        Assert.Single(log.Sets);
        Assert.Single(log.Changes);
    }

    [Fact]
    public async Task A_rolled_back_transaction_leaves_no_change_log_rows()
    {
        await using (var scope = _host.Scope(Actor))
        {
            var db = scope.Db();
            await using var transaction = await db.Database.BeginTransactionAsync();
            db.Items.Add(new Item { Id = Guid.CreateVersion7(), Sku = "TEST-ROLLBACK", BaseUnitCode = "EA" });
            await db.SaveChangesAsync();
            await transaction.RollbackAsync();
        }

        var log = await ReadLogAsync();
        Assert.Empty(log.Sets);
        Assert.Empty(log.Changes);
    }

    [Fact]
    public async Task Saving_without_an_actor_is_a_programming_error()
    {
        await using var scope = _host.Scope(actor: null);
        scope.Db().Items.Add(new Item { Id = Guid.CreateVersion7(), Sku = "TEST-NO-ACTOR", BaseUnitCode = "EA" });

        var error = await Assert.ThrowsAsync<InvalidOperationException>(() => scope.Db().SaveChangesAsync());
        Assert.Contains("without an actor", error.Message);
    }

    [Fact]
    public async Task A_context_without_the_change_log_interceptor_refuses_to_save()
    {
        await using var db = new PimDbContext(new DbContextOptionsBuilder<PimDbContext>()
            .UseSqlite(_host.ConnectionString, s => s.MigrationsHistoryTable(PimDbContext.MigrationsHistoryTable))
            .Options);
        db.Items.Add(new Item { Id = Guid.CreateVersion7(), Sku = "TEST-UNLOGGED", BaseUnitCode = "EA" });

        var error = await Assert.ThrowsAsync<InvalidOperationException>(() => db.SaveChangesAsync());
        Assert.Contains("rule 7", error.Message);
    }

    [Fact]
    public async Task The_migration_inserts_no_change_log_rows_and_tracking_starts_with_the_first_runtime_save()
    {
        // The committed migration is the record of the seed data; it writes nothing to the change log.
        await using (var scope = _host.Scope())
        {
            var db = scope.Db();
            Assert.Equal(20, await db.Items.CountAsync());
            Assert.Equal(0, await db.Set<ChangeSet>().CountAsync());
            Assert.Equal(0, await db.Set<Change>().CountAsync());
            Assert.Equal(0, await db.Set<ChangeKey>().CountAsync());
            Assert.Equal(0, await db.Set<ChangeColumn>().CountAsync());
            Assert.Equal(0, await db.Set<ChangeOldValue>().CountAsync());
            Assert.Equal(0, await db.Set<ChangeNewValue>().CountAsync());
        }

        await using (var scope = _host.Scope(SystemActors.Startup))
        {
            scope.Db().Items.Add(new Item { Id = Guid.CreateVersion7(), Sku = "TEST-FIRST", BaseUnitCode = "EA" });
            await scope.Db().SaveChangesAsync();
        }

        var log = await ReadLogAsync();
        Assert.Equal(SystemActors.Startup, Assert.Single(log.Sets).Actor);
        Assert.Equal("pim_items", Assert.Single(log.Changes).TableName);
    }

    private sealed record Log(
        List<ChangeSet> Sets, List<Change> Changes, List<ChangeKey> Keys, List<ChangeColumn> Columns,
        List<ChangeOldValue> OldValues, List<ChangeNewValue> NewValues);

    private async Task<Log> ReadLogAsync()
    {
        await using var scope = _host.Scope();
        var db = scope.Db();
        return new Log(
            await db.Set<ChangeSet>().ToListAsync(),
            await db.Set<Change>().ToListAsync(),
            await db.Set<ChangeKey>().ToListAsync(),
            await db.Set<ChangeColumn>().ToListAsync(),
            await db.Set<ChangeOldValue>().ToListAsync(),
            await db.Set<ChangeNewValue>().ToListAsync());
    }
}
