using System.Collections.Concurrent;
using Crossdock.Messaging.Broker;
using Crossdock.Messaging.Storage;
using Crossdock.Messaging.Topics;
using static Crossdock.Messaging.Tests.TopicTestKit;

namespace Crossdock.Messaging.Tests;

/// <summary>The lineage-aware reader: parents are finished before children, after a split and after a merge.</summary>
public sealed class TopicReaderTests : IAsyncLifetime
{
    private MessagingTestHost _host = null!;

    public async Task InitializeAsync() => _host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { BackgroundServices = false });

    public async Task DisposeAsync() => await _host.DisposeAsync();

    private async Task PublishRoundsAsync(string topic, int keys, int fromRound, int toRound)
    {
        var broker = _host.Get<MessageBroker>();
        for (var round = fromRound; round < toRound; round++)
            Assert.True((await broker.PublishAsync(topic, [.. Enumerable.Range(0, keys).Select(k => Message(k, round))])).IsSuccess);
    }

    [Fact]
    public async Task After_a_split_the_reader_finishes_the_sealed_parent_before_reading_any_child()
    {
        await _host.CreateTopicAsync("split-read", 1);
        await PublishRoundsAsync("split-read", 200, 0, 10);
        var topic = await _host.TopicAsync("split-read");
        var parent = topic.Layout.Active.Single();
        var split = await _host.SplitAsync("split-read", parent.Id, [.. parent.Range.EqualSplitPoints(3)]);
        await PublishRoundsAsync("split-read", 200, 10, 20);

        // Small polls: the children already hold records, yet none is returned until the parent is read to its end.
        var reader = new TopicReader(topic, HashRange.Full);
        var records = new List<TopicRecord>();
        while (records.Count < 4000)
        {
            var batch = reader.Poll(50);
            Assert.NotEmpty(batch);
            if (records.Count < 2000)
                Assert.Equal(records.Count + batch.Count <= 2000, batch.All(r => r.PartitionId == parent.Id));
            records.AddRange(batch);
        }

        Assert.Empty(reader.Poll());
        Assert.All(records.Take(2000), r => Assert.Equal(parent.Id, r.PartitionId));
        Assert.All(records.Skip(2000), r => Assert.Contains(r.PartitionId, split.Value.Created.Select(c => c.Id)));
        Assert.Contains(parent.Id, reader.Finished);
        Assert.Equal(2000, reader.Positions[parent.Id]);
        AssertPerKeyOrder(records, expectedPerKey: 20);
    }

    [Fact]
    public async Task After_a_merge_the_reader_finishes_both_parents_before_the_child()
    {
        await _host.CreateTopicAsync("merge-read", 2);
        await PublishRoundsAsync("merge-read", 200, 0, 10);
        var topic = await _host.TopicAsync("merge-read");
        var (left, right) = (topic.Layout.Active[0], topic.Layout.Active[1]);
        var merge = await _host.MergeAsync("merge-read", left.Id, right.Id);
        var child = Assert.Single(merge.Value.Created);
        await PublishRoundsAsync("merge-read", 200, 10, 20);

        var reader = new TopicReader(topic, HashRange.Full);
        var records = new List<TopicRecord>();
        while (records.Count < 4000)
        {
            var batch = reader.Poll(50);
            Assert.NotEmpty(batch);
            records.AddRange(batch);
        }

        var firstChild = records.FindIndex(r => r.PartitionId == child.Id);
        Assert.Equal(2000, firstChild);
        Assert.Equal(2000, records.Take(2000).Count(r => r.PartitionId == left.Id || r.PartitionId == right.Id));
        Assert.Contains(left.Id, reader.Finished);
        Assert.Contains(right.Id, reader.Finished);
        AssertPerKeyOrder(records, expectedPerKey: 20);
    }

    [Fact]
    public async Task A_reader_waits_for_a_parent_still_being_written_and_follows_a_chain_of_splits_and_merges()
    {
        await _host.CreateTopicAsync("chain", 1);
        var topic = await _host.TopicAsync("chain");
        var reader = new TopicReader(topic, HashRange.Full);
        var records = new List<TopicRecord>();

        await PublishRoundsAsync("chain", 50, 0, 2);
        records.AddRange(reader.Poll());
        var first = topic.Layout.Active.Single();
        var split = await _host.SplitAsync("chain", first.Id);
        await PublishRoundsAsync("chain", 50, 2, 4);
        records.AddRange(reader.Poll());
        var resplit = await _host.SplitAsync("chain", split.Value.Created[0].Id);
        await PublishRoundsAsync("chain", 50, 4, 6);
        records.AddRange(reader.Poll());
        var merged = await _host.MergeAsync("chain", resplit.Value.Created[1].Id, split.Value.Created[1].Id);
        Assert.True(merged.IsSuccess);
        await PublishRoundsAsync("chain", 50, 6, 8);
        records.AddRange(reader.Poll());

        Assert.Equal(400, records.Count);
        AssertPerKeyOrder(records, expectedPerKey: 8);
    }

    [Fact]
    public async Task Readers_whose_ranges_tile_the_space_see_every_record_once_keyed_and_keyless()
    {
        await _host.CreateTopicAsync("ranges", 3);
        var broker = _host.Get<MessageBroker>();
        for (var round = 0; round < 5; round++)
        {
            Assert.True((await broker.PublishAsync("ranges", [.. Enumerable.Range(0, 300).Select(k => Message(k, round))])).IsSuccess);
            Assert.True((await broker.PublishAsync("ranges", [.. Enumerable.Range(0, 300).Select(i => new AppendRecord(null, BitConverter.GetBytes(round * 1000 + i)))])).IsSuccess);
        }

        var topic = await _host.TopicAsync("ranges");
        var all = new List<TopicRecord>();
        foreach (var range in HashRange.Full.Divide(4))
        {
            var part = new TopicReader(topic, range).Poll(100_000);
            Assert.All(part.Where(r => r.Record.Key is not null), r => Assert.True(range.Contains(KeyHash.Of(r.Record.Key!))));
            all.AddRange(part);
        }

        Assert.Equal(3000, all.Count);
        Assert.Equal(3000, all.Select(r => (r.PartitionId, r.Record.Offset)).Distinct().Count());
        AssertPerKeyOrder(all.Where(r => r.Record.Key is not null), expectedPerKey: 5);
    }

    [Fact]
    public async Task A_reader_skips_ahead_when_retention_deleted_records_it_had_not_read()
    {
        await _host.CreateTopicAsync("retained", 1, LogConfig.Default with { SegmentBytes = 4096, RetentionMs = 1 });
        await PublishRoundsAsync("retained", 100, 0, 10);
        var topic = await _host.TopicAsync("retained");
        var log = topic.Handle(topic.Layout.Active.Single().Id)!.Log!;
        Thread.Sleep(20);
        Assert.True(log.ApplyRetention() > 0);

        var reader = new TopicReader(topic, HashRange.Full);
        var records = reader.Poll(100_000);
        Assert.Equal(log.LogEndOffset - log.LogStartOffset, records.Count);
        Assert.Equal(log.LogStartOffset, records[0].Record.Offset);
    }
}

/// <summary>Producers racing a seal: every append is either below the seal's end offset or retried into a child.</summary>
public sealed class SealRaceTests : IAsyncLifetime
{
    private MessagingTestHost _host = null!;

    public async Task InitializeAsync() => _host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { BackgroundServices = false });

    public async Task DisposeAsync() => await _host.DisposeAsync();

    [Fact]
    public async Task Appends_racing_a_seal_are_retried_against_the_new_map_never_lost_and_never_duplicated()
    {
        await _host.CreateTopicAsync("race", 1);
        var broker = _host.Get<MessageBroker>();
        var topic = await _host.TopicAsync("race");
        using var stop = new CancellationTokenSource();
        var acknowledged = new ConcurrentDictionary<(string Key, int Sequence), RecordPosition>();

        // Four producers, each with its own keys, publishing one record at a time as fast as they can.
        var producers = Enumerable.Range(0, 4).Select(p => Task.Run(async () =>
        {
            var sequence = new int[25];
            var i = 0;
            while (!stop.IsCancellationRequested)
            {
                var key = (p * 25) + (i++ % 25);
                var message = Message(key, sequence[key - (p * 25)]++);
                var result = await broker.PublishAsync("race", [message]);
                Assert.True(result.IsSuccess);
                Assert.True(acknowledged.TryAdd(Parse(new LogRecord(0, 0, message.Key, message.Value, [])), result.Value.Positions[0]));
            }
        })).ToList();

        // Split and merge the whole range over and over until producers have met seals many times.
        var rounds = 0;
        while ((topic.SealRetries < 20 || rounds < 10) && rounds < 2000)
        {
            var single = topic.Layout.Active.Single();
            var split = await _host.SplitAsync("race", single.Id);
            Assert.True(split.IsSuccess);
            Assert.True((await _host.MergeAsync("race", split.Value.Created[0].Id, split.Value.Created[1].Id)).IsSuccess);
            rounds++;
        }

        await stop.CancelAsync();
        await Task.WhenAll(producers);
        Assert.True(topic.SealRetries >= 20, $"Only {topic.SealRetries} publishes met a seal in {rounds} rounds.");

        // Every acknowledged record is stored exactly once, at the position it was acknowledged with.
        var stored = ReadEveryLog(topic);
        Assert.Equal(acknowledged.Count, stored.Count);
        foreach (var record in stored)
            Assert.Equal(acknowledged[Parse(record.Record)], new RecordPosition(record.PartitionId, record.Record.Offset));

        // No sealed partition holds a record at or past its end offset, and the reader sees every record in per-key order.
        foreach (var partition in topic.Layout.Partitions.Where(p => !p.IsActive))
            Assert.Equal(partition.Seal!.EndOffset, topic.Handle(partition.Id)!.Log!.LogEndOffset);
        var read = ReadAtLeast(new TopicReader(topic, HashRange.Full), acknowledged.Count);
        Assert.Equal(acknowledged.Count, read.Count);
        AssertPerKeyOrder(read);
    }

    [Fact]
    public async Task A_seal_that_cannot_be_recorded_is_undone_and_waiting_producers_carry_on()
    {
        await _host.CreateTopicAsync("undone", 1);
        var topic = await _host.TopicAsync("undone");
        var partition = topic.Layout.Active.Single();
        var broker = _host.Get<MessageBroker>();
        Assert.True((await broker.PublishAsync("undone", [Message(1, 0)])).IsSuccess);

        // Seal in memory, as a split does, then abort as if recording had failed; a producer waits in between.
        var end = topic.Seal(partition.Id);
        var prepared = topic.Prepare([new PartitionInfo(Guid.CreateVersion7(), HashRange.Full, DateTime.UtcNow, null, [partition.Id])]);
        var waiting = broker.PublishAsync("undone", [Message(1, 1)]).AsTask();
        await Task.Delay(50);
        Assert.False(waiting.IsCompleted);
        topic.Abort([partition.Id], prepared);

        var result = await waiting;
        Assert.True(result.IsSuccess);
        Assert.Equal(new RecordPosition(partition.Id, end), result.Value.Positions[0]);
        Assert.Null(topic.Handle(partition.Id)!.Log!.SealedEndOffset);
        Assert.False(Directory.Exists(prepared[0].Directory));
        Assert.Single(topic.Layout.Partitions);
    }
}
