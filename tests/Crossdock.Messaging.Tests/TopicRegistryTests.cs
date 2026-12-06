using Crossdock.Infrastructure.ChangeLog;
using Crossdock.Messaging.Data.Entities;
using Crossdock.Messaging.Storage;
using Crossdock.Messaging.Topics;
using Microsoft.EntityFrameworkCore;

namespace Crossdock.Messaging.Tests;

public sealed class TopicRegistryTests : IAsyncLifetime
{
    private const string Actor = "test:user";
    private MessagingTestHost _host = null!;

    public async Task InitializeAsync() => _host = await MessagingTestHost.StartAsync();

    public async Task DisposeAsync() => await _host.DisposeAsync();

    [Fact]
    public async Task The_migration_seeds_the_cleanup_and_fsync_policy_codes()
    {
        await using var scope = _host.Scope();
        Assert.Equal(["COMPACT", "DELETE", "DELETE_COMPACT"], await scope.Db().CleanupPolicies.Select(p => p.Code).OrderBy(c => c).ToListAsync());
        Assert.Equal(["ACK", "OS", "PERIODIC"], await scope.Db().FsyncPolicies.Select(p => p.Code).OrderBy(c => c).ToListAsync());
    }

    [Fact]
    public async Task A_topic_created_without_a_config_gets_Kafkas_defaults_and_unlimited_retention_bytes_has_no_row()
    {
        await using (var scope = _host.Scope(Actor))
            Assert.True((await scope.Get<TopicCommands>().CreateAsync("orders.events")).IsSuccess);

        await using (var scope = _host.Scope())
        {
            var topic = (await scope.Get<TopicRegistry>().FindAsync("orders.events")).Value;
            Assert.Equal(LogConfig.Default, topic.Config);
            Assert.Equal(1024 * 1024 * 1024, topic.Config.SegmentBytes);
            Assert.Equal(7L * 24 * 3600 * 1000, topic.Config.RetentionMs);
            Assert.Null(topic.Config.RetentionBytes);
            Assert.Equal(CleanupPolicy.Delete, topic.Config.CleanupPolicy);
            Assert.Equal(FsyncPolicy.OperatingSystem, topic.Config.FsyncPolicy);
            Assert.Equal(7, topic.Id.Version);

            var config = await scope.Db().TopicConfigs.SingleAsync(c => c.TopicId == topic.Id);
            Assert.Equal((PolicyCodes.Delete, PolicyCodes.FsyncOperatingSystem), (config.CleanupPolicyCode, config.FsyncPolicyCode));
            Assert.Empty(await scope.Db().TopicRetentionBytes.ToListAsync());
            Assert.Empty(await scope.Db().TopicFlushMessages.ToListAsync());
            Assert.Empty(await scope.Db().TopicFlushIntervals.ToListAsync());
        }
    }

    public static TheoryData<string> Overrides => ["size-limited", "fsync-ack", "fsync-messages", "fsync-interval", "fsync-both"];

    [Theory]
    [MemberData(nameof(Overrides))]
    public async Task Every_setting_round_trips_through_the_tables(string name)
    {
        var config = new LogConfig
        {
            SegmentBytes = 4096,
            SegmentMs = 1000,
            IndexIntervalBytes = 128,
            RetentionMs = 2000,
            RetentionBytes = name == "size-limited" ? 10_000_000 : null,
            CleanupPolicy = CleanupPolicy.DeleteAndCompact,
            DeleteRetentionMs = 3000,
            MinCleanableDirtyRatio = 0.25,
            FsyncPolicy = name switch
            {
                "fsync-ack" => FsyncPolicy.BeforeAcknowledgement,
                "fsync-messages" => new FsyncPolicy.Periodic(Messages: 500, IntervalMs: null),
                "fsync-interval" => new FsyncPolicy.Periodic(Messages: null, IntervalMs: 250),
                "fsync-both" => new FsyncPolicy.Periodic(Messages: 500, IntervalMs: 250),
                _ => FsyncPolicy.OperatingSystem,
            },
        };

        await using (var scope = _host.Scope(Actor))
            Assert.True((await scope.Get<TopicCommands>().CreateAsync(name, config)).IsSuccess);

        await using (var scope = _host.Scope())
            Assert.Equal(config, (await scope.Get<TopicRegistry>().FindAsync(name)).Value.Config);
    }

    [Theory]
    [InlineData("")]
    [InlineData(".")]
    [InlineData("..")]
    [InlineData("has space")]
    [InlineData("slash/topic")]
    public async Task Invalid_names_are_refused(string name)
    {
        await using var scope = _host.Scope(Actor);
        Assert.Equal(TopicErrorCode.InvalidName, (await scope.Get<TopicCommands>().CreateAsync(name)).Error.Code);
    }

    [Fact]
    public async Task A_name_of_249_characters_is_the_longest_allowed()
    {
        await using var scope = _host.Scope(Actor);
        var registry = scope.Get<TopicCommands>();
        Assert.True((await registry.CreateAsync(new string('a', 249))).IsSuccess);
        Assert.Equal(TopicErrorCode.InvalidName, (await registry.CreateAsync(new string('a', 250))).Error.Code);
    }

    [Fact]
    public async Task Duplicate_names_invalid_configs_and_unknown_topics_are_expected_errors()
    {
        await using var scope = _host.Scope(Actor);
        var registry = scope.Get<TopicCommands>();
        Assert.True((await registry.CreateAsync("dup")).IsSuccess);

        Assert.Equal(TopicErrorCode.TopicExists, (await registry.CreateAsync("dup")).Error.Code);
        Assert.Equal(TopicErrorCode.InvalidConfig, (await registry.CreateAsync("bad", LogConfig.Default with { SegmentBytes = 10 })).Error.Code);
        Assert.Equal(TopicErrorCode.InvalidConfig, (await registry.CreateAsync("bad", LogConfig.Default with { MinCleanableDirtyRatio = 2 })).Error.Code);
        Assert.Equal(TopicErrorCode.InvalidConfig, (await registry.CreateAsync("bad", LogConfig.Default with { RetentionBytes = 0 })).Error.Code);
        Assert.Equal(TopicErrorCode.InvalidConfig, (await registry.CreateAsync("bad", LogConfig.Default with { FsyncPolicy = new FsyncPolicy.Periodic(null, null) })).Error.Code);
        Assert.Equal(TopicErrorCode.InvalidConfig, (await registry.CreateAsync("bad", LogConfig.Default with { FsyncPolicy = new FsyncPolicy.Periodic(0, 100) })).Error.Code);
        Assert.Equal(TopicErrorCode.InvalidConfig, (await registry.CreateAsync("bad", LogConfig.Default with { FsyncPolicy = new FsyncPolicy.Periodic(100, 0) })).Error.Code);
        Assert.Equal(TopicErrorCode.TopicNotFound, (await scope.Get<TopicRegistry>().FindAsync("nope")).Error.Code);
    }

    [Fact]
    public async Task The_database_refuses_out_of_range_settings_even_without_the_registry()
    {
        await using var scope = _host.Scope(Actor);
        var db = scope.Db();
        var topic = new Topic { Id = Guid.CreateVersion7(), Name = "raw" };
        db.Topics.Add(topic);
        foreach (var row in TopicConfigRows.From(topic.Id, LogConfig.Default))
            db.Add(row);
        db.TopicConfigs.Local.Single().MinCleanableDirtyRatio = 1.5;

        await Assert.ThrowsAsync<DbUpdateException>(() => db.SaveChangesAsync());
    }

    public static TheoryData<string, bool, bool> MismatchedFlushRows => new()
    {
        { PolicyCodes.FsyncPeriodic, false, false },
        { PolicyCodes.FsyncOperatingSystem, true, false },
        { PolicyCodes.FsyncOperatingSystem, false, true },
        { PolicyCodes.FsyncOnAcknowledgement, true, true },
    };

    [Theory]
    [MemberData(nameof(MismatchedFlushRows))]
    public async Task Flush_rows_that_do_not_match_the_fsync_policy_are_refused_when_read(string code, bool messagesRow, bool intervalRow)
    {
        // Written straight to the tables, past the registry: PERIODIC needs at least one flush row, OS and ACK take none.
        Guid id;
        await using (var scope = _host.Scope(Actor))
        {
            var db = scope.Db();
            var topic = new Topic { Id = Guid.CreateVersion7(), Name = "mismatched" };
            id = topic.Id;
            db.Topics.Add(topic);
            foreach (var row in TopicConfigRows.From(topic.Id, LogConfig.Default))
                db.Add(row);
            db.TopicConfigs.Local.Single().FsyncPolicyCode = code;
            if (messagesRow)
                db.TopicFlushMessages.Add(new TopicFlushMessages { TopicId = id, Messages = 10 });
            if (intervalRow)
                db.TopicFlushIntervals.Add(new TopicFlushInterval { TopicId = id, IntervalMs = 10 });
            await db.SaveChangesAsync();
        }

        await using var read = _host.Scope();
        var error = await Assert.ThrowsAsync<InvalidOperationException>(() => read.Get<TopicRegistry>().FindAsync("mismatched"));
        Assert.Contains(id.ToString(), error.Message);
    }

    [Fact]
    public async Task Creating_a_topic_is_change_logged_with_the_actor()
    {
        await using (var scope = _host.Scope(Actor))
            await scope.Get<TopicCommands>().CreateAsync("logged", LogConfig.Default with { RetentionBytes = 1_000_000 });

        await using var read = _host.Scope();
        var set = Assert.Single(await read.Db().Set<ChangeSet>().ToListAsync());
        Assert.Equal(Actor, set.Actor);
        Assert.Equal(
            ["messaging_partitions", "messaging_topic_configs", "messaging_topic_partition_bounds", "messaging_topic_retention_bytes", "messaging_topics"],
            (await read.Db().Set<Change>().Select(c => c.TableName).ToListAsync()).Order(StringComparer.Ordinal));
    }
}
