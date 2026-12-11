using System.Collections.Concurrent;
using System.Data.Common;
using System.Text.RegularExpressions;
using Crossdock.Wire.Events;
using Crossdock.Wire.Requests;
using Crossdock.Eventing.Outbox;
using Crossdock.Messaging.Events;
using Crossdock.Messaging.Exchanges;
using Crossdock.Messaging.Storage;
using Crossdock.Messaging.Tests.Scheduling;
using Crossdock.Tests;
using Microsoft.Data.Sqlite;
using Microsoft.EntityFrameworkCore;
using Microsoft.EntityFrameworkCore.Diagnostics;
using Microsoft.EntityFrameworkCore.Infrastructure;
using Microsoft.EntityFrameworkCore.Metadata;
using Xunit.Abstractions;
using static Crossdock.Messaging.Tests.Events.EventsHost;

namespace Crossdock.Messaging.Tests.Events;

/// <summary>
/// The global rules on MSG 9's tables: every outbox, event and inbox table is normalized (rule 5, checked by the same
/// rules as every module's context), every query the dispatcher and the runners issue searches an index, and producers may
/// not forge the reserved <c>__event.</c> headers.
/// </summary>
public sealed partial class OutboxRulesTests(ITestOutputHelper output)
{
    [Fact]
    public void The_outbox_event_and_inbox_tables_follow_every_normalization_rule()
    {
        using var producer = new TestProducerDbContext(new DbContextOptionsBuilder<TestProducerDbContext>().UseSqlite("Data Source=unused.db").Options);
        using var consumer = new TestConsumerDbContext(new DbContextOptionsBuilder<TestConsumerDbContext>().UseSqlite("Data Source=unused.db").Options);
        var producerModel = producer.GetService<IDesignTimeModel>().Model;
        var consumerModel = consumer.GetService<IDesignTimeModel>().Model;

        var violations = NormalizationRules.Check(producerModel).Concat(NormalizationRules.Check(consumerModel)).ToList();
        Assert.True(violations.Count == 0, string.Join(Environment.NewLine, violations));

        var tables = producerModel.GetEntityTypes().Select(e => e.GetTableName()).Concat(consumerModel.GetEntityTypes().Select(e => e.GetTableName())).ToHashSet();
        foreach (var expected in new[]
                 {
                     "tprod_outbox_messages", "tprod_outbox_aggregate_sequences", "tprod_outbox_event_test_order_placed_v1",
                     "tprod_outbox_event_test_shipment_planned_v1_lines_lot", "tcons_inbox_handlers", "tcons_inbox_messages", "tcons_inbox_message_positions",
                 })
            Assert.Contains(expected, tables);
        Assert.All(producerModel.GetEntityTypes().Where(e => e.GetTableName()!.StartsWith("tprod_outbox", StringComparison.Ordinal)).SelectMany(e => e.GetProperties()),
            p => Assert.False(p.IsNullable, $"{p.DeclaringType.DisplayName()}.{p.Name} is nullable"));
    }

    [Fact]
    public async Task Every_outbox_dispatch_handler_inbox_and_prune_query_searches_an_index_and_never_scans_a_table()
    {
        var recorder = new EventsSqlRecorder();
        var probe = new RecordingProbe();
        var behaviour = new TestHandlerBehaviour { FailWith = (e, _) => e.Sku == "POISON" ? new InvalidOperationException("poison") : null };
        var host = await EventsHost.StartAsync(new EventsHostOptions { Probe = probe, Behaviour = behaviour, ShipmentHandler = true, ExtraInterceptors = [recorder] });
        try
        {
            await EventuallyAsync(() => OutboxKillTests.RoutableAsync(host, TestShipmentPlanned.WireName), "the handlers subscribed");
            var order = Guid.CreateVersion7();
            await host.PlaceOrderAsync(order, "SKU-1", 1);
            await host.PlaceOrderAsync(order, "SKU-2", 1, newOrder: false);
            await host.PlaceOrderAsync(Guid.CreateVersion7(), "POISON", 1);
            await using (var scope = host.Scope(Clerk))
            {
                await scope.Get<OutboxWriter<TestProducerDbContext>>().AddAsync(OutboxBehaviourTests.Shipment(Guid.CreateVersion7()) with { Note = "n", ReturnTo = new TestAddress("a", "b") });
                await scope.Get<TestProducerDbContext>().SaveChangesAsync();
            }

            await EventuallyAsync(() => probe.Handled.Count == 3 && probe.Failures.Count == 5, "handled and dead-lettered");
            await host.Get<IEventPublisher>().PublishAsync(probe.Published.First()); // a duplicate
            await EventuallyAsync(() => probe.Duplicates.Count == 1, "the duplicate skipped");
            await host.ReserveRunner().PruneAsync();
            await EventuallyAsync(async () => await ProducerFileAsync(host.ContentRoot, db => db.Set<OutboxMessage>().CountAsync()) == 0, "the outbox emptied"); // read without the recorder: the test's own count is not an API query

            var statements = recorder.Statements.Where(s => !s.Sql.Contains("sqlite_master", StringComparison.Ordinal)).ToList(); // not creating the test databases
            Assert.Contains(statements, s => s.Sql.Contains("inbox_handlers", StringComparison.Ordinal)); // the runner's startup lookup
            Assert.Contains(statements, s => s.Sql.Contains("outbox_messages", StringComparison.Ordinal));
            Assert.Contains(statements, s => s.Sql.Contains("inbox_messages", StringComparison.Ordinal));
            Assert.Contains(statements, s => s.Sql.Contains("inbox_message_positions", StringComparison.Ordinal));
            Assert.Contains(statements, s => s.Sql.Contains("outbox_event_test_shipment_planned_v1_lines_lot", StringComparison.Ordinal));
            await host.StopAsync();
            await AssertNoTableScansAsync(host.ContentRoot, statements);
        }
        finally
        {
            await host.DisposeAsync();
        }
    }

    [Fact]
    public async Task Producers_may_not_set_the_reserved_event_headers()
    {
        await using var host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { BackgroundServices = false });
        await host.CreateTopicAsync("t", 1);
        await host.DeclareQueueAsync("q");
        foreach (var name in new[] { EventHeaders.Version, EventHeaders.MessageId, EventHeaders.AggregateId, EventHeaders.Sequence, EventHeaders.OccurredAt, EventHeaders.CorrelationId, EventHeaders.Source, "__event.anything" })
        {
            var forged = new AppendRecord(null, [1], Headers: [new RecordHeader(name, new byte[16])]);
            var published = await host.Get<Crossdock.Messaging.Broker.MessageBroker>().PublishAsync("t", [forged]);
            Assert.Equal(Crossdock.Messaging.Broker.PublishErrorCode.ReservedHeader, published.Error.Code);
            Assert.Contains("'__event.'", published.Error.Message, StringComparison.Ordinal);
            var routed = await host.ExchangeAsync(c => c.HandleAsync(new PublishToExchange("", "q", forged)));
            Assert.Equal(ExchangeErrorCode.ReservedHeader, routed.Error.Code);
        }

        Assert.Empty((await host.TopicAsync("t")).Records());
    }

    [Fact]
    public void The_event_headers_round_trip_and_a_record_with_missing_or_malformed_headers_is_not_an_event()
    {
        var e = new OutgoingEvent("orders", Guid.CreateVersion7(), "order-placed", Guid.CreateVersion7(), 42, new DateTimeOffset(2026, 12, 7, 9, 0, 0, 123, TimeSpan.Zero), Guid.NewGuid(), [1]);
        var headers = EventHeaders.For(e);
        Assert.Equal(
            ["__event.version", "__event.message-id", "__event.aggregate-id", "__event.sequence", "__event.occurred-at", "__event.correlation-id", "__event.source"],
            headers.Select(h => h.Key));
        Assert.Equal(new EventStamp(e.MessageId, e.AggregateId, 42, e.OccurredAt, e.CorrelationId, "orders"), EventHeaders.Of(headers));
        Assert.Equal(e.MessageId.ToString("N"), Convert.ToHexStringLower(headers[1].Value!)); // RFC 9562 byte order

        Assert.Null(EventHeaders.Of(null));
        Assert.Null(EventHeaders.Of([.. headers.Where(h => h.Key != EventHeaders.Source)]));
        Assert.Null(EventHeaders.Of([.. headers.Select(h => h.Key == EventHeaders.Version ? h with { Value = [2] } : h)]));
        Assert.Null(EventHeaders.Of([.. headers.Select(h => h.Key == EventHeaders.MessageId ? h with { Value = new byte[15] } : h)]));
        Assert.Null(EventHeaders.Of([.. headers.Select(h => h.Key == EventHeaders.Source ? h with { Value = [0xFF] } : h)]));
    }

    private async Task AssertNoTableScansAsync(string contentRoot, List<RecordedStatement> statements)
    {
        var failures = new List<string>();
        foreach (var group in statements.GroupBy(s => s.Database))
        {
            await using var connection = new SqliteConnection(new SqliteConnectionStringBuilder { DataSource = Path.Combine(contentRoot, group.Key), Pooling = false }.ToString());
            await connection.OpenAsync();
            foreach (var statement in group.DistinctBy(s => s.Sql))
            {
                await using var command = connection.CreateCommand();
                command.CommandText = "EXPLAIN QUERY PLAN " + statement.Sql;
                foreach (var (name, value) in statement.Parameters)
                    command.Parameters.AddWithValue(name, value ?? DBNull.Value);
                var plan = new List<string>();
                await using (var reader = await command.ExecuteReaderAsync())
                {
                    while (await reader.ReadAsync())
                        plan.Add(reader.GetString(3));
                }

                output.WriteLine($"[{group.Key}] {statement.Sql}");
                output.WriteLine("  => " + string.Join(" | ", plan));
                failures.AddRange(plan.Where(d => ScanPattern().IsMatch(d) && !d.StartsWith("SCAN CONSTANT ROW", StringComparison.Ordinal))
                    .Select(d => $"{d} in:{Environment.NewLine}{statement.Sql}"));
            }
        }

        Assert.True(failures.Count == 0, string.Join(Environment.NewLine + Environment.NewLine, failures));
    }

    [GeneratedRegex("^SCAN ")]
    private static partial Regex ScanPattern();

    internal sealed record RecordedStatement(string Database, string Sql, IReadOnlyList<(string Name, object? Value)> Parameters);

    /// <summary>Records every SELECT the test modules' contexts execute, with the database file and the parameter values.</summary>
    internal sealed class EventsSqlRecorder : DbCommandInterceptor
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
                Path.GetFileName(command.Connection!.DataSource),
                command.CommandText,
                command.Parameters.Cast<DbParameter>().Select(p => (p.ParameterName, (object?)p.Value)).ToList()));
        }
    }
}
