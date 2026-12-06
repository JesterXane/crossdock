using System.Collections.Concurrent;
using System.Data.Common;
using System.Text.RegularExpressions;
using Crossdock.Messaging.Storage;
using Crossdock.Messaging.Topics;
using Microsoft.Data.Sqlite;
using Microsoft.EntityFrameworkCore.Diagnostics;
using Xunit.Abstractions;

namespace Crossdock.Messaging.Tests;

/// <summary>
/// Rule 5: no query does a full table scan. Every SELECT the topic registry, the topic commands and the broker issue is recorded and run through SQLite's
/// EXPLAIN QUERY PLAN against the migrated database; a SCAN of a table fails the test.
/// </summary>
public partial class QueryPlanTests(ITestOutputHelper output)
{
    [Fact]
    public async Task Every_topic_registry_and_topic_command_query_searches_an_index_and_never_scans_a_table()
    {
        var recorder = new SqlRecorder();
        await using var host = await MessagingTestHost.StartAsync(extraInterceptors: recorder);
        recorder.Clear(); // ignore the migration's statements

        await using (var scope = host.Scope("test:user"))
        {
            var commands = scope.Get<TopicCommands>();
            var registry = scope.Get<TopicRegistry>();
            await commands.CreateAsync("plans", LogConfig.Default with { RetentionBytes = 1000, FsyncPolicy = new FsyncPolicy.Periodic(5, 100) });
            await commands.CreateAsync("plans");
            await registry.FindAsync("plans");
            await registry.FindAsync("missing");

            // Partitions, seals, lineage, bounds and auto-scaling: every command and the layout load.
            await commands.HandleAsync(new CreateTopic("parted", LogConfig.Default with { SegmentBytes = 64 * 1024 }, 2, Autoscale: AutoscaleSettings.Default));
            var topic = (await registry.FindAsync("parted")).Value;
            var layout = await registry.LoadLayoutAsync(topic.Id);
            var split = await commands.HandleAsync(new SplitPartition("parted", layout.Active[0].Id));
            await commands.HandleAsync(new MergePartitions("parted", split.Value.Created[0].Id, split.Value.Created[1].Id));
            await registry.LoadLayoutAsync(topic.Id);
            await registry.PartitionExistsAsync(split.Value.Created[0].Id);
            await commands.HandleAsync(new ChangeTopic(
                "parted", LogConfig.Default with { SegmentBytes = 64 * 1024, RetentionBytes = 5000, FsyncPolicy = new FsyncPolicy.Periodic(5, null) },
                new PartitionBounds(1, 10), new AutoscaleChange.TurnOff()));
            await commands.HandleAsync(new ChangeTopic("parted", Autoscale: new AutoscaleChange.TurnOn(AutoscaleSettings.Default)));
            await commands.HandleAsync(new DeleteTopic("parted"));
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
                if (!scan.Success || detail.StartsWith("SCAN CONSTANT ROW", StringComparison.Ordinal))
                    continue;
                var table = aliases.GetValueOrDefault(scan.Groups["name"].Value, scan.Groups["name"].Value);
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

    [GeneratedRegex("\"(?<table>messaging_\\w+)\" AS \"(?<alias>\\w+)\"")]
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
