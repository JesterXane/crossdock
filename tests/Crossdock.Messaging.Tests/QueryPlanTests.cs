using System.Collections.Concurrent;
using System.Data.Common;
using System.Text.RegularExpressions;
using Crossdock.Messaging.Exchanges;
using Crossdock.Messaging.Groups;
using Crossdock.Messaging.Groups.DeadLetters;
using Crossdock.Messaging.Groups.Replay;
using Crossdock.Messaging.Groups.Shadows;
using Crossdock.Messaging.Groups.Retries;
using Crossdock.Messaging.Tests.Groups;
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

        await AssertNoTableScansAsync(host, recorder);
    }

    [Fact]
    public async Task Every_exchange_queue_binding_and_publish_query_searches_an_index_and_never_scans_a_table()
    {
        var recorder = new SqlRecorder();
        await using var host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { BackgroundServices = false, ExtraInterceptors = [recorder] });
        recorder.Clear(); // ignore the migration's statements

        await using (var scope = host.Scope("test:user"))
        {
            var commands = scope.Get<ExchangeCommands>();
            var registry = scope.Get<ExchangeRegistry>();
            await commands.HandleAsync(new DeclareExchange("alt", ExchangeType.Fanout));
            await commands.HandleAsync(new DeclareExchange("main", ExchangeType.Topic, "alt"));
            await commands.HandleAsync(new DeclareExchange("main", ExchangeType.Topic, "alt"));
            await commands.HandleAsync(new DeclareExchange("hdr", ExchangeType.Headers));
            await commands.HandleAsync(new DeclareExchange("hash", ExchangeType.ConsistentHash));
            await commands.HandleAsync(new DeclareQueue("q1"));
            await commands.HandleAsync(new DeclareQueue("q1"));
            await commands.HandleAsync(new DeclareQueue("q2"));
            await commands.HandleAsync(new Bind("main", new BindingDestination.ToQueue("q1"), new BindingRule.RoutingKey("a.#")));
            await commands.HandleAsync(new Bind("main", new BindingDestination.ToExchange("hdr"), new BindingRule.RoutingKey("b.*")));
            await commands.HandleAsync(new Bind("hdr", new BindingDestination.ToQueue("q2"), new BindingRule.Headers(HeaderMatchMode.Any, new Dictionary<string, string> { ["x"] = "1" })));
            await commands.HandleAsync(new Bind("hdr", new BindingDestination.ToExchange("main"), new BindingRule.Headers(HeaderMatchMode.All, new Dictionary<string, string>())));
            await commands.HandleAsync(new Bind("alt", new BindingDestination.ToQueue("q2"), new BindingRule.Fanout()));
            await commands.HandleAsync(new Bind("hash", new BindingDestination.ToQueue("q1"), new BindingRule.Weight(3)));
            await commands.HandleAsync(new PublishToExchange("main", "a.b", new AppendRecord(null, [1])));
            await commands.HandleAsync(new PublishToExchange("main", "b.c", new AppendRecord(null, [1], Headers: [new RecordHeader("x", [(byte)'1'])])));
            await commands.HandleAsync(new PublishToExchange("main", "zzz", new AppendRecord(null, [1])));
            await commands.HandleAsync(new PublishToExchange("", "q1", new AppendRecord(null, [1])));
            await commands.HandleAsync(new Unbind("main", new BindingDestination.ToQueue("q1"), new BindingRule.RoutingKey("a.#")));
            await registry.TopicNamesWithPrefixAsync(ExchangeNames.ExchangeTopicPrefix);
            await registry.TopicNamesWithPrefixAsync(ExchangeNames.QueueTopicPrefix);
            var topic = await host.TopicAsync("__queue.q1");
            await registry.FindQueueByTopicAsync(topic.Id);
            await registry.FindExchangeByTopicAsync(topic.Id);
            await registry.TopicOfPartitionAsync(topic.Layout.Active[0].Id);
            await registry.ExchangesWithAlternateAsync(Guid.NewGuid());
            await commands.HandleAsync(new DeleteExchange("alt"));
            await commands.HandleAsync(new DeleteExchange("main"));
            await commands.HandleAsync(new DeleteQueue("q2"));
        }

        await host.Get<ExchangeBroker>().DeleteDrainedExchangeLogsAsync();
        await AssertNoTableScansAsync(host, recorder);
    }

    [Fact]
    public async Task Every_consumer_group_command_and_registry_query_searches_an_index_and_never_scans_a_table()
    {
        var recorder = new SqlRecorder();
        await using var host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { BackgroundServices = false, ExtraInterceptors = [recorder] });
        await using (var setup = host.Scope("test:user"))
        {
            await setup.Get<TopicCommands>().CreateAsync("orders");
            await setup.Get<ExchangeCommands>().HandleAsync(new DeclareQueue("picks"));
        }

        recorder.Clear(); // ignore the migration's and the setup's statements

        await using (var scope = host.Scope("test:user"))
        {
            var commands = scope.Get<GroupCommands>();
            var registry = scope.Get<GroupRegistry>();
            var group = (await commands.HandleAsync(new CreateGroup("g"))).Value;
            await commands.HandleAsync(new CreateGroup("g"));
            await commands.HandleAsync(new ChangeGroupSettings("g", ConsumerGroupSettings.Default with { MaxKeysInFlight = 5 }));
            var topic = (await commands.HandleAsync(new Subscribe("g", new SubscriptionTarget.Topic("orders")))).Value;
            await commands.HandleAsync(new Subscribe("g", new SubscriptionTarget.Queue("picks")));
            await commands.HandleAsync(new Subscribe("g", new SubscriptionTarget.Topic("orders")));
            await commands.HandleAsync(new SetRetryPolicy("g", new SubscriptionTarget.Topic("orders"), RetryPolicy.Default with { MaxAttempts = 3 }));
            await commands.HandleAsync(new SetRetryPolicy("g", new SubscriptionTarget.Queue("picks"), RetryPolicy.Default));
            await commands.RegisterStaticMemberAsync(group.Id, "m-1");
            await commands.RegisterStaticMemberAsync(group.Id, "m-1");
            await registry.FindAsync("g");
            await registry.FindAsync(group.Id);
            await registry.GroupsReadingAsync(topic.TopicId);
            await commands.HandleAsync(new RemoveStaticMember("g", "m-1"));
            await commands.HandleAsync(new Unsubscribe("g", new SubscriptionTarget.Topic("orders")));
            await scope.Get<TopicCommands>().HandleAsync(new DeleteTopic("orders"));
            await scope.Get<GroupCoordinator>().JoinAsync("g", "m-2");
            await commands.HandleAsync(new DeleteGroup("g"));
        }

        await AssertNoTableScansAsync(host, recorder);
    }

    [Fact]
    public async Task Every_dead_letter_command_audit_and_queue_query_searches_an_index_and_never_scans_a_table()
    {
        var recorder = new SqlRecorder();
        await using var host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { BackgroundServices = false, ExtraInterceptors = [recorder] });
        await using (var setup = host.Scope("test:user"))
        {
            await setup.Get<TopicCommands>().CreateAsync("orders");
            await setup.Get<GroupCommands>().HandleAsync(new CreateGroup("g"));
            await setup.Get<GroupCommands>().HandleAsync(new Subscribe("g", new SubscriptionTarget.Topic("orders")));
            await setup.Get<GroupCommands>().HandleAsync(new SetRetryPolicy("g", new SubscriptionTarget.Topic("orders"), RetryPolicy.Default with { MaxAttempts = 1 }));
        }

        await host.Get<Broker.MessageBroker>().PublishAsync("orders", [TopicTestKit.Message(0, 0), TopicTestKit.Message(0, 1), TopicTestKit.Message(1, 0)]);
        recorder.Clear(); // ignore the migration's and the setup's statements

        // Dead-lettering: the DLQ and its mapping are created, the letter is audited.
        var member = (await host.Get<GroupCoordinator>().JoinAsync("g")).Value;
        foreach (var delivery in member.Poll(10).Value.Where(d => d.Message.Key![^1] != (byte)'1'))
            await member.NackAsync(delivery, TimeSpan.Zero, "cannot parse");
        member.Poll(10);
        foreach (var delivery in member.Poll(10).Value.Where(d => d.Message.Key![^1] != (byte)'1'))
            await member.NackAsync(delivery, TimeSpan.Zero, "cannot parse");

        await using (var scope = host.Scope("test:user"))
        {
            var commands = scope.Get<DeadLetterCommands>();
            var target = DeadLetterTarget.Topic("orders");
            await commands.HandleAsync(new ListDeadLetterQueues("g"));
            var letters = (await commands.HandleAsync(new ListDeadLetters("g", target))).Value;
            await commands.HandleAsync(new InspectDeadLetter("g", new DeadLetterTarget.Named("__dlq.g.orders"), letters[0].Id));
            await commands.HandleAsync(new ReleaseKey("g", target, DeadLetterTestKit.KeyBytes(0)));
            await commands.HandleAsync(new RedriveDeadLetters("g", target, new DeadLetterFilter
            {
                DeadLetterIds = [letters[0].Id],
                Keys = [DeadLetterTestKit.KeyBytes(0)],
                DeadLetteredIn = new(DateTimeOffset.UnixEpoch, DateTimeOffset.MaxValue),
                Reason = "parse",
                SourcePartitions = [letters[0].SourcePartitionId],
            }));
        }

        await member.AckAsync(member.Poll(10).Value); // a redriven letter's completion is audited
        await using (var scope = host.Scope("test:user"))
        {
            var commands = scope.Get<DeadLetterCommands>();
            var all = (await commands.HandleAsync(new ListDeadLetters("g", DeadLetterTarget.Topic("orders"), IncludeResolved: true))).Value;
            foreach (var letter in all)
                await commands.HandleAsync(new DiscardDeadLetter("g", DeadLetterTarget.Topic("orders"), letter.Id));
            member.Leave();
            await scope.Get<GroupCommands>().HandleAsync(new Unsubscribe("g", new SubscriptionTarget.Topic("orders")));
            await scope.Get<TopicCommands>().HandleAsync(new DeleteTopic("orders"));
            await scope.Get<GroupCommands>().HandleAsync(new DeleteGroup("g"));
        }

        await AssertNoTableScansAsync(host, recorder);
    }

    [Fact]
    public async Task Every_replay_and_shadow_command_and_audit_query_searches_an_index_and_never_scans_a_table()
    {
        var recorder = new SqlRecorder();
        await using var host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { BackgroundServices = false, ExtraInterceptors = [recorder] });
        await using (var setup = host.Scope("test:user"))
        {
            await setup.Get<TopicCommands>().CreateAsync("orders");
            await setup.Get<GroupCommands>().HandleAsync(new CreateGroup("g"));
            await setup.Get<GroupCommands>().HandleAsync(new Subscribe("g", new SubscriptionTarget.Topic("orders")));
            await setup.Get<GroupCommands>().HandleAsync(new SetRetryPolicy("g", new SubscriptionTarget.Topic("orders"), RetryPolicy.Default with { MaxAttempts = 1 }));
        }

        await host.Get<Broker.MessageBroker>().PublishAsync("orders", [TopicTestKit.Message(0, 0), TopicTestKit.Message(1, 0)]);
        var member = (await host.Get<GroupCoordinator>().JoinAsync("g")).Value;
        foreach (var delivery in member.Poll(10).Value)
        {
            if (delivery.Message.Key![^1] == (byte)'0')
                await member.NackAsync(delivery, TimeSpan.Zero, "bad");
            else
                await member.AckAsync(delivery);
        }

        recorder.Clear(); // ignore the migration's and the setup's statements

        await using (var scope = host.Scope("test:user"))
        {
            var target = new SubscriptionTarget.Topic("orders");
            await scope.Get<ReplayCommands>().HandleAsync(new RewindGroup("g", target, new RewindTo.Earliest())); // supersedes the letter
            await scope.Get<GroupCommands>().HandleAsync(new CreateGroup("late"));
            await scope.Get<GroupCommands>().HandleAsync(new Subscribe("late", target, new RewindTo.Time(DateTimeOffset.UnixEpoch)));
            var shadows = scope.Get<ShadowCommands>();
            await shadows.HandleAsync(new CreateShadow("g", "g-v2"));
            await shadows.HandleAsync(new CompareShadow("g-v2", ["host"]));
            await shadows.HandleAsync(new CreateShadow("late", "late-v2"));
            await shadows.HandleAsync(new RemoveShadow("late-v2"));
            await scope.Get<GroupCommands>().HandleAsync(new DeleteGroup("g-v2"));
        }

        await using (var scope = host.Scope("test:user"))
            await scope.Get<ShadowCommands>().HandleAsync(new PromoteShadow("g-v2", TimeSpan.Zero));
        await host.Get<GroupCoordinator>().JoinAsync("g"); // starts the promoted group (registry, sinks, shadow flag)
        await using (var scope = host.Scope("test:user"))
            await scope.Get<GroupCommands>().HandleAsync(new DeleteGroup("late"));

        await AssertNoTableScansAsync(host, recorder);
    }

    [Fact]
    public async Task Every_scheduling_ttl_and_lane_query_searches_an_index_and_never_scans_a_table()
    {
        var recorder = new SqlRecorder();
        var options = new MessagingTestHostOptions { BackgroundServices = false, ExtraInterceptors = [recorder] };
        var host = await MessagingTestHost.StartAsync(options);
        try
        {
            recorder.Clear(); // ignore the migration's statements
            Guid released, cancelled, waiting;
            await using (var scope = host.Scope("test:user"))
            {
                var topics = scope.Get<TopicCommands>();
                var exchanges = scope.Get<ExchangeCommands>();
                var scheduling = scope.Get<Crossdock.Messaging.Scheduling.SchedulingCommands>();
                await topics.HandleAsync(new CreateTopic("t", Ttl: TimeSpan.FromMinutes(5)));
                await topics.HandleAsync(new ChangeTopic("t", Ttl: new TtlChange.Set(TimeSpan.FromMinutes(2))));
                await topics.HandleAsync(new ChangeTopic("t", Ttl: new TtlChange.Remove()));
                await exchanges.HandleAsync(new DeclareQueue("q", Ttl: TimeSpan.FromMinutes(5), Lanes: Crossdock.Messaging.Groups.Priority.LaneWeights.Default));
                await exchanges.HandleAsync(new DeclareQueue("q", Ttl: TimeSpan.FromMinutes(5), Lanes: Crossdock.Messaging.Groups.Priority.LaneWeights.Default));
                await exchanges.HandleAsync(new ChangeQueue("q", new TtlChange.Set(TimeSpan.FromMinutes(1)), new Crossdock.Messaging.Groups.Priority.LaneWeights(1, 1, 1)));
                await exchanges.HandleAsync(new DeclareExchange("x", ExchangeType.Direct));
                await exchanges.HandleAsync(new Bind("x", new BindingDestination.ToQueue("q"), new BindingRule.RoutingKey("k")));

                var message = new AppendRecord(null, "m"u8.ToArray());
                released = (await scheduling.HandleAsync(new Crossdock.Messaging.Scheduling.ScheduleMessage(
                    new Crossdock.Messaging.Scheduling.ScheduleTarget.Topic("t"), message, new Crossdock.Messaging.Scheduling.DeliveryTime.After(TimeSpan.Zero)))).Value.ScheduleId;
                await scheduling.HandleAsync(new Crossdock.Messaging.Scheduling.ScheduleMessage(
                    new Crossdock.Messaging.Scheduling.ScheduleTarget.Queue("q"), message, new Crossdock.Messaging.Scheduling.DeliveryTime.After(TimeSpan.Zero)));
                await scheduling.HandleAsync(new Crossdock.Messaging.Scheduling.ScheduleMessage(
                    new Crossdock.Messaging.Scheduling.ScheduleTarget.Exchange("x", "k"), message, new Crossdock.Messaging.Scheduling.DeliveryTime.After(TimeSpan.Zero)));
                cancelled = (await scheduling.HandleAsync(new Crossdock.Messaging.Scheduling.ScheduleMessage(
                    new Crossdock.Messaging.Scheduling.ScheduleTarget.Topic("t"), message, new Crossdock.Messaging.Scheduling.DeliveryTime.After(TimeSpan.FromDays(1))))).Value.ScheduleId;
                waiting = (await scheduling.HandleAsync(new Crossdock.Messaging.Scheduling.ScheduleMessage(
                    new Crossdock.Messaging.Scheduling.ScheduleTarget.Topic("t"), message, new Crossdock.Messaging.Scheduling.DeliveryTime.After(TimeSpan.FromDays(1))))).Value.ScheduleId;
                await scheduling.HandleAsync(new Crossdock.Messaging.Scheduling.CancelScheduled(cancelled));
            }

            await host.Get<Crossdock.Messaging.Scheduling.MessageScheduler>().WhenIdleAsync();
            await host.Get<Crossdock.Messaging.Scheduling.MessageScheduler>().FlushAuditAsync();
            await AssertNoTableScansAsync(host, recorder);
            await host.StopAsync(); // a restart rebuilds the index and reconciles the audit
            var restarted = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { BackgroundServices = false, ExtraInterceptors = [recorder], Reuse = host });
            recorder.Clear(); // the startup's migration check and MSG 5 reconciliation are not scheduling queries (the audit writes were checked above)
            await using (var scope = restarted.Scope("test:user"))
            {
                var scheduling = scope.Get<Crossdock.Messaging.Scheduling.SchedulingCommands>();
                await scheduling.HandleAsync(new Crossdock.Messaging.Scheduling.InspectScheduled(released));
                await scheduling.HandleAsync(new Crossdock.Messaging.Scheduling.InspectScheduled(cancelled));
                await scheduling.HandleAsync(new Crossdock.Messaging.Scheduling.InspectScheduled(waiting));
                await scheduling.HandleAsync(new Crossdock.Messaging.Scheduling.CancelScheduled(released));
                await scheduling.HandleAsync(new Crossdock.Messaging.Scheduling.ListScheduled());
                await scope.Get<ExchangeCommands>().HandleAsync(new DeleteQueue("q"));
                await scope.Get<TopicCommands>().HandleAsync(new DeleteTopic("t"));
            }

            await AssertNoTableScansAsync(restarted, recorder);
            await restarted.StopAsync();
        }
        finally
        {
            await host.DisposeAsync();
        }
    }

    private async Task AssertNoTableScansAsync(MessagingTestHost host, SqlRecorder recorder)
    {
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
