using System.Collections.Concurrent;
using System.Data.Common;
using System.Text.RegularExpressions;
using Crossdock.Pim.Contracts;
using Crossdock.Pim.Data.Seed;
using Microsoft.Data.Sqlite;
using Microsoft.EntityFrameworkCore.Diagnostics;
using Xunit.Abstractions;

namespace Crossdock.Pim.Tests;

/// <summary>
/// Rule 5: no API query does a full table scan. Every SQL statement the catalog issues is recorded and run through
/// SQLite's EXPLAIN QUERY PLAN against the migrated database; a SCAN of a table fails the test.
/// </summary>
public partial class QueryPlanTests(ITestOutputHelper output)
{
    // Tables a query may scan, each with its reason. Only tiny reference tables qualify. Empty: every PIM query searches an index.
    private static readonly IReadOnlyDictionary<string, string> ScanAllowlist = new Dictionary<string, string>();

    [Fact]
    public async Task Every_catalog_query_searches_an_index_and_never_scans_a_table()
    {
        var recorder = new SqlRecorder();
        await using var host = await PimTestHost.StartAsync(recorder);
        recorder.Clear(); // ignore the migration's statements

        await using (var scope = host.Scope())
        {
            var catalog = scope.Get<IItemCatalog>();
            await catalog.GetByIdAsync(new ItemId(PimSeed.ItemId(2)));
            await catalog.GetBySkuAsync("HK-1005");
            await catalog.GetBySkuAsync("NOPE");
            await catalog.GetManyBySkuAsync(["HK-1005"]);
            await catalog.GetManyBySkuAsync(["HK-1001", "HK-1002", "MRO-2001", "NOPE"]);
            var first = await catalog.ListItemsAsync(null, 7);
            var second = await catalog.ListItemsAsync(first.Value.NextCursor, 7);
            await catalog.ListItemsAsync(second.Value.NextCursor, 7);
            await catalog.ConvertAsync(new ItemId(PimSeed.ItemId(5)), 1, "PALLET", "EA");
            await catalog.ConvertBySkuAsync("HK-1001", 37, "EA", "CASE");
            await catalog.ConvertBySkuAsync("HK-1001", 1, "XCS", "EA");
        }

        var statements = recorder.Statements.ToList();
        Assert.NotEmpty(statements);

        await using var connection = new SqliteConnection(host.ConnectionString);
        await connection.OpenAsync();

        var failures = new List<string>();
        foreach (var statement in statements.DistinctBy(s => s.Sql))
        {
            var aliases = AliasPattern().Matches(statement.Sql).ToDictionary(m => m.Groups["alias"].Value, m => m.Groups["table"].Value);
            var plan = await ExplainAsync(connection, statement);
            output.WriteLine(statement.Sql);
            output.WriteLine("  => " + string.Join(" | ", plan));
            foreach (var detail in plan)
            {
                var scan = ScanPattern().Match(detail);
                if (!scan.Success || detail.Contains("VIRTUAL TABLE", StringComparison.Ordinal) || detail.StartsWith("SCAN CONSTANT ROW", StringComparison.Ordinal))
                    continue;

                var table = aliases.GetValueOrDefault(scan.Groups["name"].Value, scan.Groups["name"].Value);
                if (!ScanAllowlist.ContainsKey(table))
                    failures.Add($"{detail} (table {table}) in:{Environment.NewLine}{statement.Sql}");
            }
        }

        Assert.True(failures.Count == 0, string.Join(Environment.NewLine + Environment.NewLine, failures));
    }

    private static async Task<List<string>> ExplainAsync(SqliteConnection connection, RecordedStatement statement)
    {
        await using var command = connection.CreateCommand();
        command.CommandText = "EXPLAIN QUERY PLAN " + statement.Sql;
        foreach (var (name, value) in statement.Parameters)
            command.Parameters.AddWithValue(name, value ?? DBNull.Value);

        var details = new List<string>();
        await using var reader = await command.ExecuteReaderAsync();
        while (await reader.ReadAsync())
            details.Add(reader.GetString(3));
        return details;
    }

    [GeneratedRegex("^SCAN (?<name>\\S+)")]
    private static partial Regex ScanPattern();

    [GeneratedRegex("\"(?<table>pim_\\w+)\" AS \"(?<alias>\\w+)\"")]
    private static partial Regex AliasPattern();

    private sealed record RecordedStatement(string Sql, IReadOnlyList<(string Name, object? Value)> Parameters);

    /// <summary>Records every SELECT the context executes, with its parameter values.</summary>
    private sealed class SqlRecorder : DbCommandInterceptor
    {
        private readonly ConcurrentQueue<RecordedStatement> _statements = new();

        public IEnumerable<RecordedStatement> Statements => _statements;

        public void Clear() => _statements.Clear();

        public override ValueTask<InterceptionResult<DbDataReader>> ReaderExecutingAsync(
            DbCommand command, CommandEventData eventData, InterceptionResult<DbDataReader> result, CancellationToken cancellationToken = default)
        {
            Record(command);
            return ValueTask.FromResult(result);
        }

        public override InterceptionResult<DbDataReader> ReaderExecuting(DbCommand command, CommandEventData eventData, InterceptionResult<DbDataReader> result)
        {
            Record(command);
            return result;
        }

        public override ValueTask<InterceptionResult<object>> ScalarExecutingAsync(
            DbCommand command, CommandEventData eventData, InterceptionResult<object> result, CancellationToken cancellationToken = default)
        {
            Record(command);
            return ValueTask.FromResult(result);
        }

        private void Record(DbCommand command)
        {
            if (!command.CommandText.TrimStart().StartsWith("SELECT", StringComparison.OrdinalIgnoreCase))
                return;
            _statements.Enqueue(new RecordedStatement(
                command.CommandText,
                command.Parameters.Cast<DbParameter>().Select(p => (p.ParameterName, (object?)p.Value)).ToList()));
        }
    }
}
