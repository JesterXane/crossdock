using Crossdock.Infrastructure.ChangeLog;
using Microsoft.EntityFrameworkCore;

namespace Crossdock.Tests;

/// <summary>Rule 7: every module DbContext logs its changes through the shared change-log tables.</summary>
public class ChangeLogRuleTests
{
    public static TheoryData<string> Contexts => ModuleDbContexts.Names;

    [Theory]
    [MemberData(nameof(Contexts))]
    public void Every_module_DbContext_derives_from_ChangeLoggedDbContext_and_maps_the_change_log(string contextName)
    {
        var type = ModuleDbContexts.Find(contextName);
        Assert.True(typeof(ChangeLoggedDbContext).IsAssignableFrom(type), $"{type.Name} must derive from {nameof(ChangeLoggedDbContext)}.");

        using var context = ModuleDbContexts.Create(type);
        var prefix = ((ChangeLoggedDbContext)context).TablePrefix;
        var tables = context.Model.GetEntityTypes()
            .Where(e => ChangeLogModel.IsChangeLogEntity(e.ClrType))
            .Select(e => e.GetTableName())
            .Order(StringComparer.Ordinal);

        Assert.Equal(
            new[] { "change_columns", "change_keys", "change_new_values", "change_old_values", "change_sets", "changes" }.Select(t => prefix + t),
            tables);
    }

    [Theory]
    [MemberData(nameof(Contexts))]
    public void Every_table_of_a_module_uses_the_module_prefix(string contextName)
    {
        using var context = ModuleDbContexts.Create(ModuleDbContexts.Find(contextName));
        var prefix = ((ChangeLoggedDbContext)context).TablePrefix;

        Assert.All(context.Model.GetEntityTypes(), e => Assert.StartsWith(prefix, e.GetTableName(), StringComparison.Ordinal));
    }
}
