using System.Buffers.Binary;
using System.Text;
using Crossdock.Messaging.Broker;
using Crossdock.Messaging.Data.Entities;
using Crossdock.Messaging.Exchanges;
using Crossdock.Messaging.Groups;
using Crossdock.Messaging.Groups.DeadLetters;
using Crossdock.Messaging.Groups.Offsets;
using Crossdock.Messaging.Storage;
using Crossdock.Messaging.Topics;
using Microsoft.EntityFrameworkCore;
using Microsoft.Extensions.Time.Testing;
using static Crossdock.Messaging.Tests.Groups.DeadLetterTestKit;
using static Crossdock.Messaging.Tests.TopicTestKit;

namespace Crossdock.Messaging.Tests.Groups;

/// <summary>
/// MSG 5 poison isolation and dead letters: a message that fails every attempt goes to the subscription's dead-letter queue,
/// its key is parked while every other key flows, and a redrive (or a release, or a discard) finishes it, in order, once.
/// </summary>
public sealed class DeadLetterTests : IAsyncLifetime
{
    private readonly FakeTimeProvider _time = new(GroupTestKit.Start);
    private readonly List<MessagingTestHost> _hosts = [];
    private MessagingTestHost _host = null!;

    public async Task InitializeAsync() => _host = await StartAsync();

    public async Task DisposeAsync()
    {
        for (var i = _hosts.Count - 1; i >= 0; i--)
            await _hosts[i].DisposeAsync(); // the first host owns the directory: disposed last
    }

    private async Task<MessagingTestHost> StartAsync(MessagingTestHost? reuse = null)
    {
        var host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { Time = _time, Jitter = FixedJitter.Full, BackgroundServices = false, Reuse = reuse });
        _hosts.Add(host);
        return host;
    }

    /// <summary>Stops the broker and starts it again on the same files, as a restart would.</summary>
    private async Task RestartAsync()
    {
        await _host.StopAsync();
        _host = await StartAsync(_hosts[0]);
    }

    private GroupCoordinator Coordinator => _host.Get<GroupCoordinator>();

    private static bool IsKey(GroupDelivery delivery, params int[] keys) => keys.Any(k => delivery.KeyText() == Key(k));

    /// <summary>Publishes <paramref name="perKey"/> messages for key 0 (the poisoned one) and keys 1 to <paramref name="others"/>.</summary>
    private async Task PublishKeysAsync(string topic, int others, int perKey, int firstSequence = 0)
    {
        var records = new List<AppendRecord>();
        for (var seq = firstSequence; seq < firstSequence + perKey; seq++)
        {
            for (var k = 0; k <= others; k++)
                records.Add(Message(k, seq));
        }

        await _host.PublishAsync(topic, records);
    }

    // ---- Done when ----

    [Fact]
    public async Task Done_when_a_poisoned_key_among_100_is_dead_lettered_while_the_others_finish_on_time_and_a_redrive_processes_it_in_order_once()
    {
        await _host.CreateTopicAsync("orders", 1);
        await _host.CreateGroupAsync("pickers", topics: ["orders"]);
        await PublishKeysAsync("orders", others: 100, perKey: 3);
        var member = await _host.JoinAsync("pickers");
        var runtime = Coordinator.Running.Single();
        var start = _time.GetUtcNow();

        var run = await member.ConsumeAsync(_time, d => IsKey(d, 0), rounds: 40);

        // The 100 other keys finish on time: every message within the first three polls (1 s), as with no poison at all.
        Assert.Equal(300, run.Processed.Count);
        Assert.True(run.Processed.Max(p => p.At) - start <= TimeSpan.FromSeconds(1), $"the last healthy message was at {run.Processed.Max(p => p.At) - start}");
        GroupTestKit.AssertPerKeyOrder(run.ProcessedDeliveries, 3);
        Assert.DoesNotContain(run.Processed, p => IsKey(p.Delivery, 0)); // key 0's later messages wait

        // Key 0's first message is tried 5 times, 1, 2, 4 and 8 s apart (full jitter at its top), then given up on.
        Assert.Equal([1, 2, 3, 4, 5], run.Failed.Select(f => f.Delivery.Attempt));
        Assert.Equal([0, 1_000, 3_000, 7_000, 15_000], run.Failed.Select(f => (long)(f.At - start).TotalMilliseconds));
        Assert.All(run.Failed, f => Assert.Equal("key-0000:0", f.Delivery.Text()));

        // It is in the dead-letter queue with its reason and attempt count, and the key is parked on it.
        var letter = Assert.Single(await _host.LettersAsync("pickers", "orders"));
        Assert.Equal(
            ("key-0000", "key-0000:0", FailureKind.Nack, "cannot parse", 5, 0L, DeadLetterStatus.Open, true),
            (Encoding.UTF8.GetString(letter.Original.Key!), Encoding.UTF8.GetString(letter.Original.Value!), letter.Reason, letter.Detail, letter.Attempts,
                letter.SourceOffset, letter.Status, letter.KeyParkedOnIt));
        var parked = Assert.Single(runtime.Parked);
        Assert.Equal((letter.Id, ParkState.DeadLettered, 2), (parked.DeadLetterId, parked.State, parked.HeldInPartition));

        // The handler is fixed; a redrive of key 0 processes the letter, then the key's held messages, in order, once each.
        var redriven = await _host.RedriveAsync("pickers", "orders", new DeadLetterFilter { Keys = [KeyBytes(0)] });
        Assert.Equal([letter.Id], redriven.DeadLetterIds);
        var after = await member.DrainAsync();

        Assert.Equal(["key-0000:0", "key-0000:1", "key-0000:2"], after.Select(d => d.Text()));
        Assert.Equal(letter.Id, after[0].Redrive?.DeadLetterId);
        Assert.Equal(("orders", 0L), (after[0].Topic, after[0].Redrive!.SourceOffset));
        Assert.All(after.Skip(1), d => Assert.Null(d.Redrive));
        Assert.Empty(runtime.Parked);
        Assert.Empty(await member.DrainAsync());
        Assert.Equal(DeadLetterStatus.Resolved, Assert.Single(await _host.LettersAsync("pickers", "orders", includeResolved: true)).Status);
        Assert.Empty(await _host.LettersAsync("pickers", "orders"));
    }

    [Fact]
    public async Task A_nack_that_is_not_retryable_dead_letters_at_once_as_a_nack_failure_and_a_retryable_one_does_not()
    {
        await _host.CreateTopicAsync("orders", 1);
        await _host.CreateGroupAsync("pickers", topics: ["orders"]);
        await _host.PublishAsync("orders", [Message(0, 0), Message(1, 0)]);
        var member = await _host.JoinAsync("pickers");
        var first = member.PollOk();
        Assert.Equal(2, first.Count);

        Assert.True((await member.NackAsync(first.Single(d => IsKey(d, 0)), TimeSpan.Zero, "cannot be decoded", retryable: false)).IsSuccess);
        Assert.True((await member.NackAsync(first.Single(d => IsKey(d, 1)), TimeSpan.Zero, "try again")).IsSuccess);

        var letter = Assert.Single(await _host.LettersAsync("pickers", "orders"));
        Assert.Equal((FailureKind.Nack, 1, "cannot be decoded"), (letter.Reason, letter.Attempts, letter.Detail));
        Assert.Equal(Key(0), Encoding.UTF8.GetString(letter.Original.Key!));
        var retried = Assert.Single(member.PollOk()); // key 1 comes back for its second attempt; key 0 never does
        Assert.True(IsKey(retried, 1));
        Assert.Equal(2, retried.Attempt);
    }

    // ---- The dead-letter queue ----

    [Fact]
    public async Task The_dead_letter_queue_is_a_hidden_one_partition_topic_and_the_letter_carries_the_original_and_the_reserved_headers()
    {
        await _host.CreateTopicAsync("orders", 1);
        var group = await _host.CreateGroupAsync("pickers", topics: ["orders"]);
        await _host.PublishAsync("orders", [Message(0, 0) with { Headers = [new RecordHeader("trace", "abc"u8.ToArray())] }]);
        var member = await _host.JoinAsync("pickers");
        var source = Assert.Single(member.PollOk());
        await member.NackAsync(source, TimeSpan.Zero, "first");
        for (var i = 0; i < 4; i++)
            await member.NackAsync(Assert.Single(member.PollOk()), TimeSpan.Zero, "the warehouse rejected the item");

        var dlq = await _host.Get<MessageBroker>().GetTopicAsync("__dlq.pickers.orders");
        Assert.NotNull(dlq);
        Assert.Single(dlq.Layout.Partitions);
        Assert.Equal((long.MaxValue, CleanupPolicy.Delete, FsyncPolicy.BeforeAcknowledgement), (dlq.Definition.Config.RetentionMs, dlq.Definition.Config.CleanupPolicy, dlq.Definition.Config.FsyncPolicy));
        Assert.Null(dlq.Definition.Autoscale);
        Assert.Equal(new PartitionBounds(1, 1), dlq.Definition.Bounds);

        var record = Assert.Single(dlq.Layout.Partitions.Select(p => dlq.Handle(p.Id)!.Log!).Select(log => log.Read(0, 1 << 20).Value.Records.Single()));
        Assert.Equal(
            ["trace", "__dlq.version", "__dlq.id", "__dlq.reason", "__dlq.reason.detail", "__dlq.attempts", "__dlq.group", "__dlq.source.topic",
                "__dlq.source.partition", "__dlq.source.offset", "__dlq.source.timestamp"],
            record.Headers.Select(h => h.Key));
        Assert.Equal(_time.GetUtcNow().ToUnixTimeMilliseconds(), record.Timestamp); // the dead-letter time
        Assert.Equal("NACK", Encoding.UTF8.GetString(record.Headers.Single(h => h.Key == "__dlq.reason").Value!));
        Assert.Equal(5, BinaryPrimitives.ReadInt32BigEndian(record.Headers.Single(h => h.Key == "__dlq.attempts").Value));
        Assert.Equal(group.Id, new Guid(record.Headers.Single(h => h.Key == "__dlq.group").Value, bigEndian: true));

        var letter = DeadLetterFormat.Decode(record);
        Assert.Equal(source.Message.Key, letter.Original.Key);
        Assert.Equal(source.Message.Value, letter.Original.Value);
        Assert.Equal((source.Message.Timestamp, 0L), (letter.Original.Timestamp, letter.Original.Offset));
        Assert.Equal("trace", Assert.Single(letter.Original.Headers).Key); // the reserved block is stripped
        Assert.Equal(("the warehouse rejected the item", source.PartitionId, source.Offset), (letter.Headers.Detail, letter.Headers.SourcePartitionId, letter.Headers.SourceOffset));

        await using var scope = _host.Scope();
        var db = scope.Db();
        var mapping = await db.DeadLetterQueues.AsNoTracking().SingleAsync();
        Assert.Equal((group.Id, dlq.Id), (mapping.GroupId, mapping.DlqTopicId));
        var row = await db.DeadLetterRecords.AsNoTracking().SingleAsync();
        Assert.Equal((letter.Headers.Id, 0L, "NACK", 5, source.Offset), (row.DeadLetterId, row.DlqOffset, row.ReasonCode, row.Attempts, row.SourceOffset));
        Assert.Equal("the warehouse rejected the item", (await db.DeadLetterReasonDetails.AsNoTracking().SingleAsync()).Detail);
        Assert.Equal(source.Message.Key, (await db.DeadLetterKeys.AsNoTracking().SingleAsync()).Key);
        var action = await db.DeadLetterActions.AsNoTracking().SingleAsync();
        Assert.Equal((DeadLetterCodes.DeadLettered, DeadLetterQueues.Actor), (action.ActionCode, action.Actor));

        var listed = Assert.Single((await _host.DlqOkAsync(c => c.HandleAsync(new ListDeadLetterQueues("pickers")))));
        Assert.Equal(("__dlq.pickers.orders", "orders"), (listed.DlqTopic, listed.SourceTopic));
    }

    [Fact]
    public async Task A_lease_that_expires_every_attempt_is_dead_lettered_as_VISIBILITY_TIMEOUT_with_no_detail()
    {
        await _host.CreateTopicAsync("orders", 1);
        await _host.CreateGroupAsync("pickers", new ConsumerGroupSettings { VisibilityTimeoutMs = 1_000 }, topics: ["orders"]);
        await _host.PublishAsync("orders", [Message(0, 0), Message(0, 1)]);
        var member = await _host.JoinAsync("pickers");

        for (var round = 0; round < 80; round++)
        {
            member.PollOk(); // leased and never acked
            _time.Advance(TimeSpan.FromMilliseconds(500));
            await Coordinator.TickAsync();
        }

        var letter = Assert.Single(await _host.LettersAsync("pickers", "orders"));
        Assert.Equal((FailureKind.VisibilityTimeout, (string?)null, 5, "key-0000:0"), (letter.Reason, letter.Detail, letter.Attempts, Encoding.UTF8.GetString(letter.Original.Value!)));
        Assert.Single(await _host.LettersAsync("pickers", "orders", new DeadLetterFilter { Reason = "visibility" }));
        Assert.Single(Coordinator.Running.Single().Parked);
    }

    [Fact]
    public async Task A_keyless_record_is_dead_lettered_without_parking_anything()
    {
        await _host.CreateTopicAsync("orders", 1);
        await _host.CreateGroupAsync("pickers", topics: ["orders"]);
        await _host.PublishAsync("orders", [new AppendRecord(null, "bad"u8.ToArray()), new AppendRecord(null, "good"u8.ToArray()), Message(1, 0)]);
        var member = await _host.JoinAsync("pickers");

        var run = await member.ConsumeAsync(_time, d => d.Text() == "bad", rounds: 40);

        Assert.Equal(["good", "key-0001:0"], run.ProcessedDeliveries.Select(d => d.Text()).Order(StringComparer.Ordinal));
        var letter = Assert.Single(await _host.LettersAsync("pickers", "orders"));
        Assert.Null(letter.Original.Key);
        Assert.False(letter.KeyParkedOnIt);
        Assert.Empty(Coordinator.Running.Single().Parked);
        Assert.Empty(await member.DrainAsync());
    }

    // ---- Restart ----

    [Fact]
    public async Task A_restart_mid_retry_keeps_the_failed_attempts_and_a_restart_after_parking_keeps_the_park()
    {
        await _host.CreateTopicAsync("orders", 1);
        await _host.CreateGroupAsync("pickers", topics: ["orders"]);
        await PublishKeysAsync("orders", others: 1, perKey: 3);
        var member = await _host.JoinAsync("pickers");
        var before = await member.ConsumeAsync(_time, d => IsKey(d, 0), rounds: 3); // two failed attempts, at 0 and 1 s
        Assert.Equal([1, 2], before.Failed.Select(f => f.Delivery.Attempt));

        await RestartAsync();
        member = await _host.JoinAsync("pickers");
        var resumed = await member.ConsumeAsync(_time, d => IsKey(d, 0), rounds: 40);
        Assert.Equal([3, 4, 5], resumed.Failed.Select(f => f.Delivery.Attempt)); // the count carried over the restart
        Assert.Empty(resumed.Processed); // key 1 was done before the restart, and is not delivered again
        var letter = Assert.Single(await _host.LettersAsync("pickers", "orders"));
        Assert.Equal(5, letter.Attempts);

        await RestartAsync();
        await _host.PublishAsync("orders", [Message(0, 3), Message(1, 3)]);
        member = await _host.JoinAsync("pickers");
        var parked = Assert.Single(Coordinator.Running.Single().Parked);
        Assert.Equal((letter.Id, ParkState.DeadLettered), (parked.DeadLetterId, parked.State));
        Assert.Equal(["key-0001:3"], (await member.DrainAsync()).Select(d => d.Text())); // key 0 is still parked
        Assert.Single(await _host.LettersAsync("pickers", "orders")); // and was not dead-lettered twice

        await _host.RedriveAsync("pickers", "orders", DeadLetterFilter.All);
        Assert.Equal(["key-0000:0", "key-0000:1", "key-0000:2", "key-0000:3"], (await member.DrainAsync()).Select(d => d.Text()));
    }

    [Fact]
    public async Task A_version_1_offsets_record_written_by_MSG_4_is_still_read_after_the_upgrade()
    {
        await _host.CreateTopicAsync("orders", 1);
        var group = await _host.CreateGroupAsync("pickers", topics: ["orders"]);
        await _host.PublishAsync("orders", [.. Enumerable.Range(0, 10).Select(i => Message(i, 0))]);
        var first = await _host.JoinAsync("pickers"); // a first ack creates __consumer_offsets
        await first.AckOkAsync([first.PollOk(1).Single()]);
        first.Leave();
        var partition = (await _host.TopicAsync("orders")).Layout.Partitions.Single().Id;
        var v1 = new byte[21 + 16];
        v1[0] = 1;
        BinaryPrimitives.WriteInt64BigEndian(v1.AsSpan(1), 6); // committed 6
        BinaryPrimitives.WriteInt64BigEndian(v1.AsSpan(9), GroupTestKit.Start.ToUnixTimeMilliseconds());
        BinaryPrimitives.WriteInt32BigEndian(v1.AsSpan(17), 1);
        BinaryPrimitives.WriteInt64BigEndian(v1.AsSpan(21), 7); // and offset 7 acked
        BinaryPrimitives.WriteInt64BigEndian(v1.AsSpan(29), 8);
        var offsets = await _host.TopicAsync(OffsetsStore.TopicName);
        Assert.True((await offsets.PublishAsync([new AppendRecord(OffsetRecord.EncodeKey(new OffsetKey(group.Id, partition)), v1)])).IsSuccess);

        await RestartAsync();
        var member = await _host.JoinAsync("pickers");

        Assert.Equal([6L, 8, 9], (await member.DrainAsync()).Select(d => d.Offset));
    }

    [Theory]
    [InlineData(true)]
    [InlineData(false)]
    public async Task After_a_crash_between_giving_up_and_the_source_ack_the_restart_finishes_the_letter_exactly_once(bool appendedBeforeTheCrash)
    {
        await _host.CreateTopicAsync("orders", 1);
        var group = await _host.CreateGroupAsync("pickers", topics: ["orders"]);
        await _host.PublishAsync("orders", [Message(0, 0), Message(0, 1), Message(1, 0)]);
        var member = await _host.JoinAsync("pickers");
        await member.ConsumeAsync(_time, d => IsKey(d, 0) || d.Text() == "key-0001:0", rounds: 40); // two letters: key 0, then key 1
        var letters = await _host.LettersAsync("pickers", "orders");
        Assert.Equal(2, letters.Count);
        member.Leave();

        // The state a crash leaves: key 1's park pending, its source offset unacked; its letter appended, or not yet.
        var partition = (await _host.TopicAsync("orders")).Layout.Partitions.Single().Id;
        var key = new OffsetKey(group.Id, partition);
        var saved = Coordinator.Offsets.Get(key)!;
        var park1 = saved.Parks.Single(p => p.Key!.SequenceEqual(KeyBytes(1)));
        var crashed = saved with
        {
            Acked = [.. saved.Acked.Where(r => !(r.Start <= park1.ParkedOffset && park1.ParkedOffset < r.End))],
            Parks = [.. saved.Parks.Where(p => p != park1), park1 with
            {
                State = ParkState.Pending,
                DeadLetterId = appendedBeforeTheCrash ? park1.DeadLetterId : Guid.CreateVersion7(),
                DlqPosition = appendedBeforeTheCrash ? letters[1].DlqOffset : letters[1].DlqOffset + 1,
            }],
        };
        Assert.True(crashed.HasPendingDeadLetters);
        await Coordinator.Offsets.WriteAsync(key, crashed, 1_000_000);

        await RestartAsync();
        member = await _host.JoinAsync("pickers"); // the group starts and finishes the half-written letter first

        var after = await _host.LettersAsync("pickers", "orders");
        Assert.Equal(appendedBeforeTheCrash ? 2 : 3, after.Count); // found by its id, or appended once now
        Assert.Equal(after.Count, after.Select(l => l.Id).Distinct().Count());
        var parks = Coordinator.Running.Single().Parked;
        Assert.All(parks, p => Assert.Equal(ParkState.DeadLettered, p.State));
        Assert.Equal(after[^1].Id, parks.Single(p => p.Key!.SequenceEqual(KeyBytes(1))).DeadLetterId);
        Assert.Empty(await member.DrainAsync()); // key 1's message is acked in the source, not delivered again
        await using var scope = _host.Scope();
        Assert.Equal(after.Count, await scope.Db().DeadLetterRecords.CountAsync());
    }

    // ---- Redrive ----

    /// <summary>
    /// Dead-letters keys 0 to 5 one after another, 20 s apart; keys 1 and 4 fail with "warehouse timeout", the others with
    /// "cannot parse". Each key has a second message, held while it is parked.
    /// </summary>
    private async Task<(GroupMember Member, IReadOnlyList<DeadLetter> Letters)> SixLettersAsync(string group = "pickers")
    {
        await _host.CreateTopicAsync("orders", 2);
        await _host.CreateGroupAsync(group, topics: ["orders"]);
        var member = await _host.JoinAsync(group);
        for (var k = 0; k < 6; k++)
        {
            await _host.PublishAsync("orders", [Message(k, 0), Message(k, 1)]);
            await member.ConsumeAsync(_time, _ => true, rounds: 40, reasonOf: d => IsKey(d, 1, 4) ? "warehouse timeout" : "cannot parse");
        }

        var letters = await _host.LettersAsync(group, "orders");
        Assert.Equal([Key(0), Key(1), Key(2), Key(3), Key(4), Key(5)], letters.Select(l => Encoding.UTF8.GetString(l.Original.Key!)));
        return (member, letters);
    }

    [Fact]
    public async Task A_redrive_takes_the_letters_each_filter_matches_and_every_key_is_then_processed_in_order_once()
    {
        var (member, letters) = await SixLettersAsync();
        IReadOnlyList<Guid> Ids(params int[] keys) => [.. keys.Select(k => letters[k].Id)];

        // Lists: criteria are ANDed, the values of one criterion ORed.
        Assert.Equal(Ids(0), (await _host.LettersAsync("pickers", "orders", new DeadLetterFilter { Keys = [KeyBytes(0), KeyBytes(1)], Reason = "parse" })).Select(l => l.Id));

        // Reason text (case ignored).
        Assert.Equal(Ids(1, 4), (await _host.RedriveAsync("pickers", "orders", new DeadLetterFilter { Reason = "TIMEOUT" })).DeadLetterIds);
        // Key.
        Assert.Equal(Ids(0), (await _host.RedriveAsync("pickers", "orders", new DeadLetterFilter { Keys = [KeyBytes(0)] })).DeadLetterIds);
        // Time range of dead-lettering.
        var at = letters[2].DeadLetteredAt;
        Assert.Equal(Ids(2), (await _host.RedriveAsync("pickers", "orders", new DeadLetterFilter { DeadLetteredIn = new(at.AddSeconds(-1), at.AddSeconds(1)) })).DeadLetterIds);
        // Source partition.
        var partition = letters[3].SourcePartitionId;
        var inPartition = new[] { 3, 5 }.Where(k => letters[k].SourcePartitionId == partition).ToArray();
        Assert.Equal(Ids(inPartition), (await _host.RedriveAsync("pickers", "orders", new DeadLetterFilter { SourcePartitions = [partition] })).DeadLetterIds);
        // One letter, or all the open ones.
        var rest = new[] { 3, 5 }.Except(inPartition).ToArray();
        if (rest.Length > 0)
            Assert.Equal(Ids(rest), (await _host.RedriveAsync("pickers", "orders", DeadLetterFilter.One(letters[rest[0]].Id))).DeadLetterIds);
        var nothing = await _host.DlqAsync(c => c.HandleAsync(new RedriveDeadLetters("pickers", DeadLetterTarget.Topic("orders"), DeadLetterFilter.All)));
        Assert.Equal(DeadLetterErrorCode.NothingToRedrive, nothing.Error.Code); // every letter is being redriven already

        var processed = await member.DrainAsync();
        Assert.Equal(12, processed.Count);
        Assert.Equal(12, processed.Select(d => d.Text()).Distinct().Count()); // once each
        GroupTestKit.AssertPerKeyOrder(processed, 2);
        Assert.Equal(6, processed.Count(d => d.Redrive is not null));
        Assert.Empty(Coordinator.Running.Single().Parked);
        Assert.All(await _host.LettersAsync("pickers", "orders", includeResolved: true), l => Assert.Equal(DeadLetterStatus.Resolved, l.Status));
    }

    [Fact]
    public async Task A_redrive_is_processed_by_its_own_group_only()
    {
        await _host.CreateTopicAsync("orders", 1);
        await _host.CreateGroupAsync("pickers", topics: ["orders"]);
        await _host.CreateGroupAsync("auditors", topics: ["orders"]);
        await PublishKeysAsync("orders", others: 3, perKey: 2);
        var auditor = await _host.JoinAsync("auditors");
        Assert.Equal(8, (await auditor.DrainAsync()).Count);
        var picker = await _host.JoinAsync("pickers");
        await picker.ConsumeAsync(_time, d => IsKey(d, 0), rounds: 40);

        await _host.RedriveAsync("pickers", "orders", DeadLetterFilter.All);

        Assert.Equal(["key-0000:0", "key-0000:1"], (await picker.DrainAsync()).Select(d => d.Text()));
        Assert.Empty(await auditor.DrainAsync()); // nothing redelivered to the other group
        var none = await _host.DlqAsync(c => c.HandleAsync(new ListDeadLetters("auditors", DeadLetterTarget.Topic("orders"))));
        Assert.Equal(DeadLetterErrorCode.NoDeadLetterQueue, none.Error.Code);
    }

    [Fact]
    public async Task A_redrive_that_fails_again_goes_back_to_the_queue_as_a_new_letter_and_the_key_stays_parked()
    {
        await _host.CreateTopicAsync("orders", 1);
        await _host.CreateGroupAsync("pickers", topics: ["orders"]);
        await PublishKeysAsync("orders", others: 1, perKey: 2);
        var member = await _host.JoinAsync("pickers");
        var runtime = Coordinator.Running.Single();
        await member.ConsumeAsync(_time, d => IsKey(d, 0), rounds: 40);
        var first = Assert.Single(await _host.LettersAsync("pickers", "orders"));

        var redrive = await _host.RedriveAsync("pickers", "orders", DeadLetterFilter.All);
        var again = await member.ConsumeAsync(_time, d => IsKey(d, 0), rounds: 40); // still broken

        Assert.Equal([1, 2, 3, 4, 5], again.Failed.Select(f => f.Delivery.Attempt)); // counted afresh
        Assert.All(again.Failed, f => Assert.Equal(first.Id, f.Delivery.Redrive?.DeadLetterId));
        var second = Assert.Single(await _host.LettersAsync("pickers", "orders"));
        Assert.NotEqual(first.Id, second.Id);
        Assert.Equal((redrive.ActionId, 5, "key-0000:0", 0L, true), (second.FromRedrive, second.Attempts, Encoding.UTF8.GetString(second.Original.Value!), second.SourceOffset, second.KeyParkedOnIt));
        var all = await _host.LettersAsync("pickers", "orders", includeResolved: true);
        Assert.Equal([DeadLetterStatus.Resolved, DeadLetterStatus.Open], all.Select(l => l.Status));
        Assert.Equal(second.Id, Assert.Single(runtime.Parked).DeadLetterId); // the park follows the new letter
        Assert.Empty(again.Processed); // key 0's second message is still held

        await using (var scope = _host.Scope())
        {
            var origin = await scope.Db().DeadLetterRedriveOrigins.AsNoTracking().SingleAsync();
            Assert.Equal(redrive.ActionId, origin.RedriveActionId);
        }

        await _host.RedriveAsync("pickers", "orders", DeadLetterFilter.All);
        Assert.Equal(["key-0000:0", "key-0000:1"], (await member.DrainAsync()).Select(d => d.Text()));
    }

    // ---- Release and discard ----

    [Fact]
    public async Task Release_resumes_the_key_and_leaves_its_letter_open_and_discard_resolves_a_letter_once_each_recorded_with_the_actor()
    {
        await _host.CreateTopicAsync("orders", 1);
        await _host.CreateGroupAsync("pickers", topics: ["orders"]);
        await PublishKeysAsync("orders", others: 1, perKey: 3);
        var member = await _host.JoinAsync("pickers");
        await member.ConsumeAsync(_time, d => IsKey(d, 0, 1), rounds: 40);
        var letters = await _host.LettersAsync("pickers", "orders");
        Assert.Equal(2, letters.Count);
        var (letter0, letter1) = (letters.Single(l => l.Original.Key!.SequenceEqual(KeyBytes(0))), letters.Single(l => l.Original.Key!.SequenceEqual(KeyBytes(1))));
        var target = DeadLetterTarget.Topic("orders");

        var parked = await _host.DlqAsync(c => c.HandleAsync(new DiscardDeadLetter("pickers", target, letter0.Id)));
        Assert.Equal(DeadLetterErrorCode.KeyParked, parked.Error.Code);

        var released = await _host.DlqOkAsync(c => c.HandleAsync(new ReleaseKey("pickers", target, KeyBytes(0))));
        Assert.Equal(letter0.Id, released.DeadLetterId);
        Assert.Equal(["key-0000:1", "key-0000:2"], (await member.DrainAsync()).Select(d => d.Text())); // its held messages, in order
        var open = (await _host.DlqOkAsync(c => c.HandleAsync(new InspectDeadLetter("pickers", target, letter0.Id))));
        Assert.Equal((DeadLetterStatus.Open, false), (open.Status, open.KeyParkedOnIt)); // the skipped letter stays open
        Assert.Equal(DeadLetterErrorCode.KeyNotParked, (await _host.DlqAsync(c => c.HandleAsync(new ReleaseKey("pickers", target, KeyBytes(0))))).Error.Code);

        var discarded = await _host.DlqOkAsync(c => c.HandleAsync(new DiscardDeadLetter("pickers", target, letter0.Id)));
        Assert.Equal(DeadLetterStatus.Resolved, (await _host.DlqOkAsync(c => c.HandleAsync(new InspectDeadLetter("pickers", target, letter0.Id)))).Status);
        Assert.Equal(DeadLetterErrorCode.AlreadyResolved, (await _host.DlqAsync(c => c.HandleAsync(new DiscardDeadLetter("pickers", target, letter0.Id)))).Error.Code);
        Assert.Empty(await member.DrainAsync()); // a discarded letter is never delivered

        // A letter being redriven cannot be discarded.
        await _host.DlqOkAsync(c => c.HandleAsync(new ReleaseKey("pickers", target, KeyBytes(1))), actor: "ops:second-operator");
        Assert.Equal(["key-0001:1", "key-0001:2"], (await member.DrainAsync()).Select(d => d.Text()));
        await _host.RedriveAsync("pickers", "orders", DeadLetterFilter.One(letter1.Id));
        Assert.Equal(DeadLetterErrorCode.RedriveInProgress, (await _host.DlqAsync(c => c.HandleAsync(new DiscardDeadLetter("pickers", target, letter1.Id)))).Error.Code);
        Assert.Equal(["key-0001:0"], (await member.DrainAsync()).Select(d => d.Text()));

        var actions = await _host.ActionsAsync();
        Assert.Equal(
            [
                (DeadLetterCodes.DeadLettered, DeadLetterQueues.Actor), (DeadLetterCodes.DeadLettered, DeadLetterQueues.Actor),
                (DeadLetterCodes.Released, Operator), (DeadLetterCodes.Discarded, Operator), (DeadLetterCodes.Released, "ops:second-operator"),
                (DeadLetterCodes.Redriven, Operator), (DeadLetterCodes.RedriveCompleted, DeadLetterQueues.Actor),
            ],
            actions.Select(a => (a.ActionCode, a.Actor)));
        await using var scope = _host.Scope();
        var db = scope.Db();
        var letterAction = await db.DeadLetterRecords.AsNoTracking().Where(r => r.DeadLetterId == letter0.Id).Select(r => r.ActionId).SingleAsync();
        Assert.Equal(letterAction, (await db.DeadLetterReleases.AsNoTracking().SingleAsync(r => r.ActionId == released.ActionId)).DeadLetterActionId);
        Assert.Equal(letterAction, (await db.DeadLetterDiscards.AsNoTracking().SingleAsync()).DeadLetterActionId);
        Assert.Equal(discarded.ActionId, (await db.DeadLetterDiscards.AsNoTracking().SingleAsync()).ActionId);
        var completion = await db.RedriveCompletions.AsNoTracking().SingleAsync();
        Assert.Equal(actions.Single(a => a.ActionCode == DeadLetterCodes.Redriven).Id, completion.RedriveActionId);
        Assert.Equal(letter1.Id, await db.RedriveItems.AsNoTracking().Join(db.DeadLetterRecords, i => i.DeadLetterActionId, r => r.ActionId, (i, r) => r.DeadLetterId).SingleAsync());
    }

    [Fact]
    public async Task The_commands_refuse_what_they_cannot_do_and_change_nothing()
    {
        await _host.CreateTopicAsync("orders", 1);
        await _host.CreateGroupAsync("pickers", topics: ["orders"]);
        var target = DeadLetterTarget.Topic("orders");

        Assert.Equal(DeadLetterErrorCode.GroupNotFound, (await _host.DlqAsync(c => c.HandleAsync(new ListDeadLetters("nobody", target)))).Error.Code);
        Assert.Equal(DeadLetterErrorCode.TargetNotFound, (await _host.DlqAsync(c => c.HandleAsync(new ListDeadLetters("pickers", DeadLetterTarget.Topic("none"))))).Error.Code);
        Assert.Equal(DeadLetterErrorCode.NoDeadLetterQueue, (await _host.DlqAsync(c => c.HandleAsync(new ListDeadLetters("pickers", target)))).Error.Code);

        await _host.PublishAsync("orders", [Message(0, 0)]);
        var member = await _host.JoinAsync("pickers");
        await member.ConsumeAsync(_time, _ => true, rounds: 40);

        Assert.Equal(DeadLetterErrorCode.InvalidFilter, (await _host.DlqAsync(c => c.HandleAsync(new RedriveDeadLetters("pickers", target, new DeadLetterFilter { Keys = [] })))).Error.Code);
        Assert.Equal(DeadLetterErrorCode.InvalidFilter, (await _host.DlqAsync(c => c.HandleAsync(new ListDeadLetters("pickers", target, new DeadLetterFilter { DeadLetteredIn = new(GroupTestKit.Start, GroupTestKit.Start) })))).Error.Code);
        Assert.Equal(DeadLetterErrorCode.NothingToRedrive, (await _host.DlqAsync(c => c.HandleAsync(new RedriveDeadLetters("pickers", target, new DeadLetterFilter { Keys = [KeyBytes(9)] })))).Error.Code);
        Assert.Equal(DeadLetterErrorCode.DeadLetterNotFound, (await _host.DlqAsync(c => c.HandleAsync(new InspectDeadLetter("pickers", target, Guid.CreateVersion7())))).Error.Code);
        Assert.Equal(DeadLetterErrorCode.KeyNotParked, (await _host.DlqAsync(c => c.HandleAsync(new ReleaseKey("pickers", target, KeyBytes(9))))).Error.Code);
        Assert.Equal([DeadLetterCodes.DeadLettered], (await _host.ActionsAsync()).Select(a => a.ActionCode)); // no failed command was recorded
    }

    // ---- Queues, splits, lag ----

    [Fact]
    public async Task A_queue_letter_holds_a_copy_of_the_message_so_it_still_resolves_after_consumed_retention_deleted_the_queue_and_exchange_segments()
    {
        var tiny = new LogConfig { SegmentBytes = 2048, IndexIntervalBytes = 256 };
        await _host.DeclareExchangeAsync("orders", ExchangeType.Fanout, config: tiny);
        await _host.DeclareQueueAsync("picks", config: tiny);
        await _host.BindQueueAsync("orders", "picks", new BindingRule.Fanout());
        await _host.CreateGroupAsync("pickers", queues: ["picks"]);
        for (var i = 0; i < 80; i++)
            await _host.PublishOkAsync("orders", "picks.east", $"m{i}:{new string('.', 100)}", key: "k" + (i % 7));
        var member = await _host.JoinAsync("pickers");
        await member.ConsumeAsync(_time, d => d.Text().StartsWith("m0:", StringComparison.Ordinal), rounds: 40);
        await _host.DlqOkAsync(c => c.HandleAsync(new ReleaseKey("pickers", DeadLetterTarget.Queue("picks"), "k0"u8.ToArray())));
        Assert.Equal(11, (await member.DrainAsync()).Count); // k0's held messages

        var cleaner = _host.Get<LogCleanerService>();
        await cleaner.ApplyConsumedRetentionAsync(CancellationToken.None);
        cleaner.RunOnce();
        var queueLog = _host.Get<MessageBroker>().TryGetOpen("__queue.picks")!.Handles.Single().Log!;
        var exchangeLog = _host.Get<MessageBroker>().TryGetOpen("__exchange.orders")!.Handles.Single().Log!;
        Assert.True(queueLog.LogStartOffset > 0 && exchangeLog.LogStartOffset > 0, "consumed retention deleted the first segments");

        var letter = Assert.Single(await _host.DlqOkAsync(c => c.HandleAsync(new ListDeadLetters("pickers", DeadLetterTarget.Queue("picks")))));
        Assert.StartsWith("m0:", Encoding.UTF8.GetString(letter.Original.Value!), StringComparison.Ordinal);
        Assert.Equal("picks.east", letter.RoutingKey);
        await _host.DlqOkAsync(c => c.HandleAsync(new RedriveDeadLetters("pickers", DeadLetterTarget.Queue("picks"), DeadLetterFilter.All)));
        var redriven = Assert.Single(await member.DrainAsync());
        Assert.Equal(("__queue.picks", "picks", "picks.east"), (redriven.Topic, redriven.Queue, redriven.RoutingKey));
        Assert.StartsWith("m0:", redriven.Text(), StringComparison.Ordinal);
    }

    [Fact]
    public async Task A_split_while_a_key_is_parked_carries_the_park_to_the_child_so_the_key_resumes_parent_first_then_child()
    {
        await _host.CreateTopicAsync("orders", 1);
        await _host.CreateGroupAsync("pickers", topics: ["orders"]);
        await PublishKeysAsync("orders", others: 19, perKey: 2);
        var member = await _host.JoinAsync("pickers");
        var runtime = Coordinator.Running.Single();
        var first = await member.ConsumeAsync(_time, d => IsKey(d, 0), rounds: 40);
        Assert.Equal(38, first.Processed.Count);
        var parent = (await _host.TopicAsync("orders")).Layout.Partitions.Single().Id;

        var split = await _host.SplitAsync("orders", parent);
        Assert.True(split.IsSuccess);
        await PublishKeysAsync("orders", others: 19, perKey: 2, firstSequence: 2);
        var children = await member.ConsumeAsync(_time, d => IsKey(d, 0), rounds: 10);

        Assert.Equal(38, children.Processed.Count); // every other key's messages in the children
        Assert.Empty(children.Failed); // key 0 waits in the child too
        var inherited = Assert.Single(runtime.Parked, p => p.Origin is not null);
        Assert.Equal(parent, inherited.Origin);
        Assert.Contains(split.Value.Created, c => c.Id == inherited.PartitionId);

        await _host.RedriveAsync("pickers", "orders", DeadLetterFilter.All);
        var key0 = await member.DrainAsync();
        Assert.Equal(["key-0000:0", "key-0000:1", "key-0000:2", "key-0000:3"], key0.Select(d => d.Text()));
        Assert.Equal(parent, key0[1].PartitionId); // the parent's held message first
        Assert.Equal(inherited.PartitionId, key0[2].PartitionId); // then the child's
        Assert.Empty(runtime.Parked);
    }

    [Fact]
    public async Task Held_messages_count_as_lag_and_the_coordinator_reports_them_so_the_lag_signal_ignores_them()
    {
        await _host.CreateTopicAsync("orders", 1);
        var group = await _host.CreateGroupAsync("pickers", topics: ["orders"]);
        await PublishKeysAsync("orders", others: 5, perKey: 3);
        var member = await _host.JoinAsync("pickers");
        await member.ConsumeAsync(_time, d => IsKey(d, 0), rounds: 40);
        var handle = (await _host.TopicAsync("orders")).Handles.Single();

        Assert.Equal(2, Coordinator.Lag(group.Id, handle)); // key 0's two held messages
        Assert.Equal(2, Coordinator.HeldIn(group.Id, handle.Id));

        await _host.DlqOkAsync(c => c.HandleAsync(new ReleaseKey("pickers", DeadLetterTarget.Topic("orders"), KeyBytes(0))));
        await member.DrainAsync();
        Assert.Equal((0L, 0), (Coordinator.Lag(group.Id, handle), Coordinator.HeldIn(group.Id, handle.Id)));
    }

    // ---- Unsubscribe, topic delete, group delete ----

    [Fact]
    public async Task Unsubscribing_keeps_the_queue_a_deleted_source_refuses_redrive_but_not_discard_and_deleting_the_group_deletes_its_queue_and_audit()
    {
        await _host.CreateTopicAsync("orders", 1);
        await _host.CreateTopicAsync("returns", 1);
        await _host.CreateGroupAsync("pickers", topics: ["orders", "returns"]);
        await _host.PublishAsync("orders", [Message(0, 0)]);
        await _host.PublishAsync("returns", [Message(0, 0)]);
        var member = await _host.JoinAsync("pickers");
        await member.ConsumeAsync(_time, _ => true, rounds: 40);
        member.Leave();

        // Unsubscribed: the letters stay, but a redrive has nowhere to go.
        Assert.True((await _host.GroupAsync(c => c.HandleAsync(new Unsubscribe("pickers", new SubscriptionTarget.Topic("orders"))))).IsSuccess);
        var named = new DeadLetterTarget.Named("__dlq.pickers.orders");
        Assert.Single(await _host.DlqOkAsync(c => c.HandleAsync(new ListDeadLetters("pickers", named))));
        Assert.Equal(DeadLetterErrorCode.NotSubscribed, (await _host.DlqAsync(c => c.HandleAsync(new RedriveDeadLetters("pickers", named, DeadLetterFilter.All)))).Error.Code);

        // The source topic is deleted: no redrive, but its letters can be listed and discarded.
        await using (var scope = _host.Scope(Actor))
            Assert.True((await scope.Get<TopicCommands>().HandleAsync(new DeleteTopic("returns"))).IsSuccess);
        var returns = new DeadLetterTarget.Named("__dlq.pickers.returns");
        var letter = Assert.Single(await _host.DlqOkAsync(c => c.HandleAsync(new ListDeadLetters("pickers", returns))));
        Assert.Equal(DeadLetterErrorCode.SourceGone, (await _host.DlqAsync(c => c.HandleAsync(new RedriveDeadLetters("pickers", returns, DeadLetterFilter.All)))).Error.Code);
        await _host.DlqOkAsync(c => c.HandleAsync(new DiscardDeadLetter("pickers", returns, letter.Id)));
        var queues = await _host.DlqOkAsync(c => c.HandleAsync(new ListDeadLetterQueues("pickers")));
        Assert.Equal([("__dlq.pickers.orders", (string?)"orders"), ("__dlq.pickers.returns", null)], queues.Select(q => (q.DlqTopic, q.SourceTopic)));
        Assert.Equal(3, (await _host.ActionsAsync()).Count); // 2 dead-lettered, 1 discarded: the deleted source's audit rows stay

        // Deleting the group deletes its queues, their mappings, its audit and its retry policies.
        Assert.True((await _host.GroupAsync(c => c.HandleAsync(new DeleteGroup("pickers")))).IsSuccess);
        Assert.Null(await _host.Get<MessageBroker>().GetTopicAsync("__dlq.pickers.orders"));
        Assert.Null(await _host.Get<MessageBroker>().GetTopicAsync("__dlq.pickers.returns"));
        await using var check = _host.Scope();
        var db = check.Db();
        Assert.Equal((0, 0, 0, 0, 0), (
            await db.DeadLetterQueues.CountAsync(), await db.DeadLetterActions.CountAsync(), await db.DeadLetterRecords.CountAsync(),
            await db.DeadLetterDiscards.CountAsync(), await db.SubscriptionRetryPolicies.CountAsync()));
    }
}
