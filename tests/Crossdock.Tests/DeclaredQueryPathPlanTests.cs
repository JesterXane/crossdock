using Crossdock.Infrastructure.Normalization;
using Microsoft.Data.Sqlite;
using Microsoft.EntityFrameworkCore;
using Microsoft.EntityFrameworkCore.Metadata;

namespace Crossdock.Tests;

/// <summary>
/// Rule 5: every declared query path is served by an index. For each module, the migrations are applied to a temporary
/// SQLite file and each path's equality lookup is run through EXPLAIN QUERY PLAN; a table SCAN fails.
/// Each module's own tests also check the SQL its API actually issues.
/// </summary>
public class DeclaredQueryPathPlanTests
{
    public static TheoryData<string> Contexts => ModuleDbContexts.Names;

    [Theory]
    [MemberData(nameof(Contexts))]
    public void Every_declared_query_path_searches_an_index(string contextName)
    {
        var path = ModuleDbContexts.TempDatabasePath();
        try
        {
            var connectionString = new SqliteConnectionStringBuilder { DataSource = path, Pooling = false }.ToString();
            using var context = ModuleDbContexts.Create(ModuleDbContexts.Find(contextName), connectionString);
            context.Database.Migrate();

            using var connection = new SqliteConnection(connectionString);
            connection.Open();

            var failures = new List<string>();
            var checkedPaths = 0;
            foreach (var entityType in ModuleDbContexts.DesignModel(context).GetEntityTypes())
            {
                foreach (var queryPath in entityType.GetQueryPaths())
                {
                    checkedPaths++;
                    var plan = Explain(connection, entityType, queryPath);
                    if (plan.Any(step => step.StartsWith("SCAN ", StringComparison.Ordinal)))
                        failures.Add($"{entityType.GetTableName()} path '{queryPath.Name}': {string.Join(" | ", plan)}");
                }
            }

            Assert.True(failures.Count == 0, string.Join(Environment.NewLine, failures));
            Assert.True(checkedPaths > 0, $"{contextName} declares no query paths.");
        }
        finally
        {
            ModuleDbContexts.DeleteDatabase(path);
        }
    }

    private static List<string> Explain(SqliteConnection connection, IEntityType entityType, QueryPath queryPath)
    {
        var table = entityType.GetTableName()!;
        var store = Microsoft.EntityFrameworkCore.Metadata.StoreObjectIdentifier.Table(table, entityType.GetSchema());
        var conditions = queryPath.Properties.Select((name, i) => $"\"{entityType.FindProperty(name)!.GetColumnName(store)}\" = $p{i}");

        using var command = connection.CreateCommand();
        command.CommandText = $"EXPLAIN QUERY PLAN SELECT * FROM \"{table}\" WHERE {string.Join(" AND ", conditions)}";
        for (var i = 0; i < queryPath.Properties.Count; i++)
            command.Parameters.AddWithValue($"$p{i}", "x");

        var plan = new List<string>();
        using var reader = command.ExecuteReader();
        while (reader.Read())
            plan.Add(reader.GetString(3));
        return plan;
    }
}
