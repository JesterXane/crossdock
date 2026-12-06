using Crossdock.Infrastructure.ChangeLog;
using Crossdock.Messaging.Broker;
using Crossdock.Messaging.Data.Entities;
using Crossdock.Messaging.Storage;
using Crossdock.Messaging.Topics;
using Microsoft.Data.Sqlite;
using Microsoft.EntityFrameworkCore;
using static Crossdock.Messaging.Tests.TopicTestKit;

namespace Crossdock.Messaging.Tests;

/// <summary>CreateTopic, ChangeTopic, DeleteTopic, SplitPartition and MergePartitions: results, typed errors, bounds and metadata.</summary>
public sealed class TopicCommandTests : IAsyncLifetime
{
    private MessagingTestHost _host = null!;

    public async Task InitializeAsync() => _host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { BackgroundServices = false });

    public async Task DisposeAsync() => await _host.DisposeAsync();

    private async Task<T> WithCommands<T>(Func<TopicCommands, Task<T>> action)
    {
        await using var scope = _host.Scope(Actor);
        return await action(scope.Get<TopicCommands>());
    }

    [Fact]
    public async Task A_topic_is_created_with_N_partitions_over_equal_ranges_and_default_bounds()
    {
        var topic = await _host.CreateTopicAsync("created", 8);

        Assert.Equal(PartitionBounds.Default, topic.Bounds);
        Assert.Null(topic.Autoscale);
        await using var scope = _host.Scope();
        var layout = await scope.Get<TopicRegistry>().LoadLayoutAsync(topic.Id);
        Assert.Equal(HashRange.Full.Divide(8), layout.Active.Select(p => p.Range));
        Assert.All(layout.Partitions, p => Assert.Equal(7, p.Id.Version));
        Assert.All(layout.Partitions, p => Assert.Empty(p.Parents));
        var bounds = await scope.Db().TopicPartitionBounds.SingleAsync(b => b.TopicId == topic.Id);
        Assert.Equal((1, 1024), (bounds.MinActive, bounds.MaxActive));
        Assert.Empty(await scope.Db().TopicAutoscales.ToListAsync());
    }

    [Fact]
    public async Task Partitions_live_in_data_messaging_topic_partition_id_one_log_per_directory()
    {
        await _host.CreateTopicAsync("layout", 2);
        Assert.True((await _host.Get<MessageBroker>().PublishAsync("layout", [Message(1, 0)])).IsSuccess);
        var topic = await _host.TopicAsync("layout");

        Assert.Equal(Path.Combine(_host.DataDirectory, "layout"), topic.Directory);
        foreach (var partition in topic.Layout.Partitions)
        {
            var directory = Path.Combine(_host.DataDirectory, "layout", partition.Id.ToString("D"));
            Assert.Equal(directory, topic.Handle(partition.Id)!.Log!.Directory);
            Assert.True(File.Exists(Path.Combine(directory, LogFiles.Name(0) + LogFiles.LogExtension)));
        }

        Assert.Equal(2, Directory.GetDirectories(topic.Directory).Length);
    }

    [Fact]
    public async Task A_split_seals_the_parent_at_its_end_offset_and_records_children_and_lineage()
    {
        var topic = await _host.CreateTopicAsync("split", 1);
        var broker = _host.Get<MessageBroker>();
        for (var i = 0; i < 10; i++)
            Assert.True((await broker.PublishAsync("split", [Message(i, 0)])).IsSuccess);
        var parent = (await _host.TopicAsync("split")).Layout.Active.Single();

        var result = await _host.SplitAsync("split", parent.Id, 1UL << 62, 1UL << 63, 3UL << 62);

        Assert.True(result.IsSuccess);
        var sealedParent = Assert.Single(result.Value.Sealed);
        Assert.Equal(10, sealedParent.Seal!.EndOffset);
        Assert.Equal(HashRange.Full.Divide(4), result.Value.Created.Select(c => c.Range));
        Assert.All(result.Value.Created, c => Assert.Equal([parent.Id], c.Parents));

        await using var scope = _host.Scope();
        var seal = await scope.Db().PartitionSeals.SingleAsync();
        Assert.Equal((parent.Id, 10L), (seal.PartitionId, seal.EndOffset));
        Assert.Equal(4, await scope.Db().PartitionLineage.CountAsync(l => l.ParentId == parent.Id));
        var layout = await scope.Get<TopicRegistry>().LoadLayoutAsync(topic.Id);
        Assert.Equal(5, layout.Partitions.Count);
        Assert.Equal(4, layout.Active.Count);
        Assert.True(HashRange.TileTheSpace(layout.Active.Select(p => p.Range)));
        Assert.Equal(result.Value.Created.Select(c => c.Id).Order(), layout.ChildrenOf(parent.Id).Order());

        var parentLog = (await _host.TopicAsync("split")).Handle(parent.Id)!.Log!;
        Assert.Equal(10, parentLog.SealedEndOffset);
        Assert.Equal(AppendErrorCode.Sealed, parentLog.Append([Message(1, 1)]).Error.Code);
    }

    [Fact]
    public async Task A_split_without_points_halves_the_range_and_a_merge_of_the_halves_restores_it()
    {
        await _host.CreateTopicAsync("halves", 1);
        var parent = (await _host.TopicAsync("halves")).Layout.Active.Single();

        var split = await _host.SplitAsync("halves", parent.Id);
        Assert.Equal(HashRange.Full.Divide(2), split.Value.Created.Select(c => c.Range));

        var merge = await _host.MergeAsync("halves", split.Value.Created[1].Id, split.Value.Created[0].Id);
        Assert.True(merge.IsSuccess);
        var child = Assert.Single(merge.Value.Created);
        Assert.Equal(HashRange.Full, child.Range);
        Assert.Equal(split.Value.Created.Select(c => c.Id).Order(), child.Parents);
        Assert.Equal(2, merge.Value.Sealed.Count);
        Assert.Single((await _host.TopicAsync("halves")).Layout.Active);
    }

    [Fact]
    public async Task Every_command_error_is_a_typed_result()
    {
        await _host.CreateTopicAsync("errors", 4, bounds: new PartitionBounds(2, 5));
        var topic = await _host.TopicAsync("errors");
        var active = topic.Layout.Active;

        // CreateTopic
        Assert.Equal(TopicErrorCode.TopicExists, (await WithCommands(c => c.HandleAsync(new CreateTopic("errors")))).Error.Code);
        Assert.Equal(TopicErrorCode.InvalidName, (await WithCommands(c => c.HandleAsync(new CreateTopic("bad name")))).Error.Code);
        Assert.Equal(TopicErrorCode.InvalidConfig, (await WithCommands(c => c.HandleAsync(new CreateTopic("x", LogConfig.Default with { SegmentBytes = 1 })))).Error.Code);
        Assert.Equal(TopicErrorCode.InvalidBounds, (await WithCommands(c => c.HandleAsync(new CreateTopic("x", Bounds: new PartitionBounds(0, 4))))).Error.Code);
        Assert.Equal(TopicErrorCode.InvalidBounds, (await WithCommands(c => c.HandleAsync(new CreateTopic("x", Bounds: new PartitionBounds(5, 4))))).Error.Code);
        Assert.Equal(TopicErrorCode.InvalidAutoscale, (await WithCommands(c => c.HandleAsync(new CreateTopic("x", Autoscale: AutoscaleSettings.Default with { MaxSplitWays = 5 })))).Error.Code);
        Assert.Equal(TopicErrorCode.OutOfBounds, (await WithCommands(c => c.HandleAsync(new CreateTopic("x", Partitions: 0)))).Error.Code);
        Assert.Equal(TopicErrorCode.OutOfBounds, (await WithCommands(c => c.HandleAsync(new CreateTopic("x", Partitions: 1025)))).Error.Code);

        // ChangeTopic and DeleteTopic
        Assert.Equal(TopicErrorCode.TopicNotFound, (await WithCommands(c => c.HandleAsync(new ChangeTopic("missing")))).Error.Code);
        Assert.Equal(TopicErrorCode.TopicNotFound, (await WithCommands(c => c.HandleAsync(new DeleteTopic("missing")))).Error.Code);
        Assert.Equal(TopicErrorCode.InvalidConfig, (await WithCommands(c => c.HandleAsync(new ChangeTopic("errors", Config: LogConfig.Default with { RetentionMs = 0 })))).Error.Code);
        Assert.Equal(TopicErrorCode.InvalidBounds, (await WithCommands(c => c.HandleAsync(new ChangeTopic("errors", Bounds: new PartitionBounds(3, 2))))).Error.Code);
        Assert.Equal(TopicErrorCode.InvalidAutoscale, (await WithCommands(c => c.HandleAsync(new ChangeTopic("errors", Autoscale: new AutoscaleChange.TurnOn(AutoscaleSettings.Default with { MergeLoadRatio = 1 }))))).Error.Code);
        Assert.Equal(TopicErrorCode.OutOfBounds, (await WithCommands(c => c.HandleAsync(new ChangeTopic("errors", Bounds: new PartitionBounds(5, 8))))).Error.Code);
        Assert.Equal(TopicErrorCode.OutOfBounds, (await WithCommands(c => c.HandleAsync(new ChangeTopic("errors", Bounds: new PartitionBounds(1, 3))))).Error.Code);

        // SplitPartition
        Assert.Equal(TopicErrorCode.TopicNotFound, (await _host.SplitAsync("missing", active[0].Id)).Error.Code);
        Assert.Equal(TopicErrorCode.PartitionNotFound, (await _host.SplitAsync("errors", Guid.CreateVersion7())).Error.Code);
        Assert.Equal(TopicErrorCode.InvalidSplitPoint, (await _host.SplitAsync("errors", active[1].Id, active[1].Range.Start)).Error.Code);
        Assert.Equal(TopicErrorCode.InvalidSplitPoint, (await _host.SplitAsync("errors", active[1].Id, active[2].Range.Start)).Error.Code);
        Assert.Equal(TopicErrorCode.InvalidSplitPoint, (await _host.SplitAsync("errors", active[1].Id, active[1].Range.Start + 2, active[1].Range.Start + 1)).Error.Code);
        Assert.Equal(TopicErrorCode.InvalidSplitPoint, (await _host.SplitAsync("errors", active[1].Id, [.. active[1].Range.EqualSplitPoints(5)])).Error.Code);
        Assert.Equal(TopicErrorCode.OutOfBounds, (await _host.SplitAsync("errors", active[0].Id, [.. active[0].Range.EqualSplitPoints(3)])).Error.Code);

        // MergePartitions
        Assert.Equal(TopicErrorCode.TopicNotFound, (await _host.MergeAsync("missing", active[0].Id, active[1].Id)).Error.Code);
        Assert.Equal(TopicErrorCode.PartitionNotFound, (await _host.MergeAsync("errors", active[0].Id, Guid.CreateVersion7())).Error.Code);
        Assert.Equal(TopicErrorCode.NotAdjacent, (await _host.MergeAsync("errors", active[0].Id, active[2].Id)).Error.Code);
        Assert.Equal(TopicErrorCode.NotAdjacent, (await _host.MergeAsync("errors", active[0].Id, active[0].Id)).Error.Code);
        Assert.Equal(TopicErrorCode.NotAdjacent, (await _host.MergeAsync("errors", active[3].Id, active[0].Id)).Error.Code);

        // A sealed partition is neither split nor merged again.
        var split = await _host.SplitAsync("errors", active[0].Id);
        Assert.True(split.IsSuccess);
        Assert.Equal(TopicErrorCode.PartitionNotActive, (await _host.SplitAsync("errors", active[0].Id)).Error.Code);
        Assert.Equal(TopicErrorCode.PartitionNotActive, (await _host.MergeAsync("errors", active[0].Id, active[1].Id)).Error.Code);
        Assert.Equal(TopicErrorCode.PartitionNotActive, (await _host.MergeAsync("errors", active[1].Id, active[0].Id)).Error.Code);

        // Nothing failed half-way: 5 active partitions tile the space, and only the one split was recorded.
        Assert.Equal(5, topic.Layout.Active.Count);
        Assert.True(HashRange.TileTheSpace(topic.Layout.Active.Select(p => p.Range)));
        await using var scope = _host.Scope();
        Assert.Equal(1, await scope.Db().PartitionSeals.CountAsync());
    }

    [Fact]
    public async Task Bounds_refuse_a_split_above_the_maximum_and_a_merge_below_the_minimum()
    {
        await _host.CreateTopicAsync("bounded", 2, bounds: new PartitionBounds(2, 3));
        var topic = await _host.TopicAsync("bounded");
        var (left, right) = (topic.Layout.Active[0], topic.Layout.Active[1]);

        Assert.Equal(TopicErrorCode.OutOfBounds, (await _host.MergeAsync("bounded", left.Id, right.Id)).Error.Code);
        Assert.Equal(TopicErrorCode.OutOfBounds, (await _host.SplitAsync("bounded", left.Id, [.. left.Range.EqualSplitPoints(3)])).Error.Code);
        Assert.True((await _host.SplitAsync("bounded", left.Id)).IsSuccess);
        Assert.Equal(TopicErrorCode.OutOfBounds, (await _host.SplitAsync("bounded", right.Id)).Error.Code);
        Assert.Equal(3, topic.Layout.Active.Count);

        // Widening the bounds allows what was refused.
        Assert.True((await WithCommands(c => c.HandleAsync(new ChangeTopic("bounded", Bounds: new PartitionBounds(1, 4))))).IsSuccess);
        Assert.True((await _host.SplitAsync("bounded", right.Id)).IsSuccess);
        Assert.Equal(4, topic.Layout.Active.Count);
    }

    [Fact]
    public async Task ChangeTopic_updates_the_config_rows_and_every_open_log_bounds_and_autoscaling()
    {
        await _host.CreateTopicAsync("changing", 2, LogConfig.Default with { SegmentBytes = 64 * 1024, RetentionBytes = 5_000_000 });
        var topic = await _host.TopicAsync("changing");
        var changedConfig = LogConfig.Default with { SegmentBytes = 128 * 1024, RetentionMs = 1234, FsyncPolicy = new FsyncPolicy.Periodic(10, null) };

        var settings = AutoscaleSettings.Default with { SplitMessagesPerSecond = 50, CooldownMs = 1000 };
        var changed = await WithCommands(c => c.HandleAsync(new ChangeTopic(
            "changing", changedConfig, new PartitionBounds(2, 10), new AutoscaleChange.TurnOn(settings))));

        Assert.True(changed.IsSuccess);
        Assert.Equal(changedConfig, changed.Value.Config);
        Assert.All(topic.Layout.Partitions, p => Assert.Equal(changedConfig, topic.Handle(p.Id)!.Log!.Config));
        Assert.Equal(changed.Value, topic.Definition);
        await using (var scope = _host.Scope())
        {
            var found = (await scope.Get<TopicRegistry>().FindAsync("changing")).Value;
            Assert.Equal(changedConfig, found.Config);
            Assert.Equal(new PartitionBounds(2, 10), found.Bounds);
            Assert.Equal(settings, found.Autoscale);
            Assert.Empty(await scope.Db().TopicRetentionBytes.ToListAsync());
            Assert.Single(await scope.Db().TopicFlushMessages.ToListAsync());
        }

        Assert.True((await WithCommands(c => c.HandleAsync(new ChangeTopic("changing", Autoscale: new AutoscaleChange.TurnOff())))).IsSuccess);
        Assert.Null(topic.Definition.Autoscale);
        await using (var scope = _host.Scope())
        {
            Assert.Empty(await scope.Db().TopicAutoscales.ToListAsync());
            Assert.Equal(changedConfig, (await scope.Get<TopicRegistry>().FindAsync("changing")).Value.Config);
        }
    }

    [Fact]
    public async Task DeleteTopic_removes_every_row_through_the_change_log_and_every_directory()
    {
        await _host.CreateTopicAsync("doomed", 2, LogConfig.Default with { SegmentBytes = 64 * 1024, RetentionBytes = 1_000_000 }, autoscale: AutoscaleSettings.Default);
        var broker = _host.Get<MessageBroker>();
        Assert.True((await broker.PublishAsync("doomed", [Message(1, 0), Message(2, 0)])).IsSuccess);
        var topic = await _host.TopicAsync("doomed");
        Assert.True((await _host.SplitAsync("doomed", topic.Layout.Active[0].Id)).IsSuccess);
        var directory = topic.Directory;
        Assert.True(Directory.Exists(directory));

        var deleted = await WithCommands(c => c.HandleAsync(new DeleteTopic("doomed")));

        Assert.True(deleted.IsSuccess);
        Assert.False(Directory.Exists(directory));
        Assert.True(topic.IsClosed);
        Assert.Equal(Broker.PublishErrorCode.TopicNotFound, (await broker.PublishAsync("doomed", [Message(1, 1)])).Error.Code);
        await using var scope = _host.Scope();
        var db = scope.Db();
        Assert.Empty(await db.Topics.ToListAsync());
        Assert.Empty(await db.TopicConfigs.ToListAsync());
        Assert.Empty(await db.TopicRetentionBytes.ToListAsync());
        Assert.Empty(await db.TopicPartitionBounds.ToListAsync());
        Assert.Empty(await db.TopicAutoscales.ToListAsync());
        Assert.Empty(await db.Partitions.ToListAsync());
        Assert.Empty(await db.PartitionSeals.ToListAsync());
        Assert.Empty(await db.PartitionLineage.ToListAsync());

        var deletedTables = await db.Set<Change>().Where(c => c.Operation == ChangeOperations.Delete).Select(c => c.TableName).Distinct().ToListAsync();
        Assert.Equal(
            ["messaging_partition_lineage", "messaging_partition_seals", "messaging_partitions", "messaging_topic_autoscale", "messaging_topic_configs",
             "messaging_topic_partition_bounds", "messaging_topic_retention_bytes", "messaging_topics"],
            deletedTables.Order(StringComparer.Ordinal));

        // The name can be used again, with new partition ids.
        await _host.CreateTopicAsync("doomed", 1);
        Assert.True((await broker.PublishAsync("doomed", [Message(1, 0)])).IsSuccess);
    }

    [Fact]
    public async Task Splits_and_merges_are_change_logged_with_the_actor()
    {
        await _host.CreateTopicAsync("audited", 1);
        var parent = (await _host.TopicAsync("audited")).Layout.Active.Single();
        var split = await _host.SplitAsync("audited", parent.Id);
        Assert.True((await _host.MergeAsync("audited", split.Value.Created[0].Id, split.Value.Created[1].Id)).IsSuccess);

        await using var scope = _host.Scope();
        var sets = await scope.Db().Set<ChangeSet>().ToListAsync();
        Assert.All(sets, s => Assert.Equal(Actor, s.Actor));
        var inserted = await scope.Db().Set<Change>().Where(c => c.Operation == ChangeOperations.Insert).Select(c => c.TableName).ToListAsync();
        Assert.Equal(3, inserted.Count(t => t == "messaging_partition_seals"));
        Assert.Equal(4, inserted.Count(t => t == "messaging_partitions"));
        Assert.Equal(4, inserted.Count(t => t == "messaging_partition_lineage"));
    }

    [Fact]
    public async Task Hash_bounds_are_stored_with_the_sign_bit_flipped_and_round_trip()
    {
        var topic = await _host.CreateTopicAsync("bounds", 4);

        await using (var connection = new SqliteConnection(_host.ConnectionString))
        {
            await connection.OpenAsync();
            await using var command = connection.CreateCommand();
            command.CommandText = "SELECT \"HashStart\", \"HashEnd\" FROM messaging_partitions ORDER BY \"HashStart\"";
            var rows = new List<(long, long)>();
            await using (var reader = await command.ExecuteReaderAsync())
            {
                while (await reader.ReadAsync())
                    rows.Add((reader.GetInt64(0), reader.GetInt64(1)));
            }

            Assert.Equal(long.MinValue, rows[0].Item1);
            Assert.Equal(long.MaxValue, rows[^1].Item2);
            Assert.Equal(HashRange.Full.Divide(4).Select(r => (OrderedHash.ToStored(r.Start), OrderedHash.ToStored(r.End))), rows);
        }

        await using var scope = _host.Scope();
        var layout = await scope.Get<TopicRegistry>().LoadLayoutAsync(topic.Id);
        Assert.Equal(HashRange.Full.Divide(4), layout.Active.Select(p => p.Range));
    }

    [Fact]
    public async Task The_database_refuses_a_partition_whose_range_ends_before_it_starts_and_bounds_below_one()
    {
        var topic = await _host.CreateTopicAsync("checks", 1);
        await using (var scope = _host.Scope(Actor))
        {
            scope.Db().Partitions.Add(new Partition { Id = Guid.CreateVersion7(), TopicId = topic.Id, HashStart = 10, HashEnd = 9, CreatedAt = DateTime.UtcNow });
            await Assert.ThrowsAsync<DbUpdateException>(() => scope.Db().SaveChangesAsync());
        }

        await using (var scope = _host.Scope(Actor))
        {
            var bounds = await scope.Db().TopicPartitionBounds.SingleAsync(b => b.TopicId == topic.Id);
            bounds.MinActive = 0;
            await Assert.ThrowsAsync<DbUpdateException>(() => scope.Db().SaveChangesAsync());
        }
    }

    [Fact]
    public async Task After_a_restart_sealed_partitions_stay_sealed_and_lineage_order_still_holds()
    {
        var host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { BackgroundServices = false });
        try
        {
            await host.CreateTopicAsync("durable", 2);
            var broker = host.Get<MessageBroker>();
            for (var s = 0; s < 5; s++)
                Assert.True((await broker.PublishAsync("durable", [.. Enumerable.Range(0, 100).Select(k => Message(k, s))])).IsSuccess);
            var parent = (await host.TopicAsync("durable")).Layout.Active[0];
            Assert.True((await host.SplitAsync("durable", parent.Id)).IsSuccess);
            for (var s = 5; s < 10; s++)
                Assert.True((await broker.PublishAsync("durable", [.. Enumerable.Range(0, 100).Select(k => Message(k, s))])).IsSuccess);
            await host.StopAsync();

            await using var restarted = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { BackgroundServices = false, Reuse = host });
            var topic = await restarted.TopicAsync("durable");
            Assert.Equal(3, topic.Layout.Active.Count);
            var sealedParent = topic.Layout.Find(parent.Id)!;
            Assert.False(sealedParent.IsActive);
            Assert.Equal(sealedParent.Seal!.EndOffset, topic.Handle(parent.Id)!.Log!.SealedEndOffset);
            Assert.Equal(AppendErrorCode.Sealed, topic.Handle(parent.Id)!.Log!.Append([Message(0, 99)]).Error.Code);

            Assert.True((await restarted.Get<MessageBroker>().PublishAsync("durable", [.. Enumerable.Range(0, 100).Select(k => Message(k, 10))])).IsSuccess);
            var records = ReadAtLeast((await restarted.Get<MessageBroker>().OpenReaderAsync("durable"))!, 1100);
            Assert.Equal(1100, records.Count);
            AssertPerKeyOrder(records, expectedPerKey: 11);
        }
        finally
        {
            await host.DisposeAsync();
        }
    }
}
