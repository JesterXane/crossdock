using System.Text;
using Crossdock.Messaging.Data.Entities;
using Crossdock.Messaging.Groups;
using Crossdock.Messaging.Groups.Replay;
using Crossdock.Messaging.Groups.Shadows;
using Crossdock.Messaging.Storage;
using Microsoft.EntityFrameworkCore;
using Microsoft.Extensions.Time.Testing;
using static Crossdock.Messaging.Tests.Groups.ReplayTestKit;
using static Crossdock.Messaging.Tests.TopicTestKit;

namespace Crossdock.Messaging.Tests.Groups;

/// <summary>
/// MSG 6 shadow groups: a shadow processes the same live messages with its own offsets; live and shadow results are
/// compared by source position in a report (matches, mismatches with both values, missing, extra, latency, duplicates, an
/// ignore list); the shadow is isolated (its publishes and its commands that touch the live group are refused; its
/// deliveries carry the flag); and it is removed with RemoveShadow.
/// </summary>
public sealed class ShadowTests : IAsyncLifetime
{
    private readonly FakeTimeProvider _time = new(GroupTestKit.Start);
    private MessagingTestHost _host = null!;

    public async Task InitializeAsync() =>
        _host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { Time = _time, Jitter = FixedJitter.None, BackgroundServices = false });

    public async Task DisposeAsync() => await _host.DisposeAsync();

    private static byte[] Bytes(string text) => Encoding.UTF8.GetBytes(text);

    /// <summary>A handler: the result is the upper-cased value; it writes production data only when the delivery is not a shadow's.</summary>
    private static async Task<int> HandleAsync(GroupMember member, Dictionary<string, string> production, Func<GroupDelivery, string>? result = null, int rounds = 100)
    {
        var handled = 0;
        for (var round = 0; round < rounds; round++)
        {
            var batch = member.PollOk();
            if (batch.Count == 0)
                break;
            foreach (var delivery in batch)
            {
                if (!delivery.IsShadow)
                    production[delivery.Text()] = "shipped"; // the handler's own database write, skipped for a shadow
                var value = result?.Invoke(delivery) ?? delivery.Text().ToUpperInvariant();
                var emitted = await member.EmitResultAsync(delivery, delivery.Message.Key, Bytes(value), [new RecordHeader("handler", Bytes("v1"))]);
                Assert.True(emitted.IsSuccess, emitted.IsFailure ? emitted.Error.Message : null);
                handled++;
            }

            await member.AckOkAsync(batch);
        }

        return handled;
    }

    private async Task<ShadowCreated> CreateShadowAsync(string live = "pickers", string shadow = "pickers-v2", DateTimeOffset? startAt = null) =>
        await _host.ShadowOkAsync(c => c.HandleAsync(new CreateShadow(live, shadow, startAt)));

    private async Task<ShadowReport> CompareAsync(string shadow = "pickers-v2", params string[] ignored) =>
        (await _host.ShadowOkAsync(c => c.HandleAsync(new CompareShadow(shadow, ignored)))).Report;

    [Fact]
    public async Task Done_when_a_shadow_processes_the_same_live_messages_and_its_results_match_in_a_report_with_no_effect_on_production_data()
    {
        await _host.CreateTopicAsync("orders", 2);
        await _host.CreateGroupAsync("pickers", topics: ["orders"]);
        await CreateShadowAsync();
        var live = await _host.JoinAsync("pickers");
        var shadow = await _host.JoinAsync("pickers-v2");
        await _host.PublishAsync("orders", [.. Enumerable.Range(0, 200).Select(i => Message(i % 20, i / 20))]);

        var production = new Dictionary<string, string>();
        Assert.Equal(200, await HandleAsync(live, production));
        var writesByLive = production.Count;
        _time.Advance(TimeSpan.FromMilliseconds(15));
        Assert.Equal(200, await HandleAsync(shadow, production));

        var report = await CompareAsync();
        Assert.Equal(200, report.Matches);
        Assert.Empty(report.Mismatches);
        Assert.Empty(report.Missing);
        Assert.Empty(report.Extra);
        Assert.Equal(0, report.Duplicates);
        Assert.Equal((200, 15L, 15L), (report.Latency.Count, report.Latency.MinMs, report.Latency.P95Ms));
        Assert.Equal(200, writesByLive);
        Assert.Equal(200, production.Count); // the shadow wrote nothing to production data
    }

    [Fact]
    public async Task The_report_shows_a_mismatch_with_both_values_missing_and_extra_results_duplicates_and_latency_and_is_audited()
    {
        await _host.CreateTopicAsync("orders", 1);
        await _host.CreateGroupAsync("pickers", topics: ["orders"]);
        var created = await CreateShadowAsync();
        var live = await _host.JoinAsync("pickers");
        var shadow = await _host.JoinAsync("pickers-v2");
        await _host.PublishAsync("orders", [.. Enumerable.Range(0, 10).Select(k => Message(k, 0))]);

        // Live: answers every message but key 9, and answers key 0 twice (a redelivery). Shadow: a different answer for key 3, none
        // for key 5, and one for key 9, which live never answered.
        var liveBatch = live.PollOk();
        foreach (var d in liveBatch.Where(d => d.KeyText() != Key(9)))
            await live.EmitResultAsync(d, d.Message.Key, Bytes(d.Text() + "!"));
        var first = liveBatch.Single(d => d.KeyText() == Key(0));
        await live.EmitResultAsync(first, first.Message.Key, Bytes(first.Text() + "!"));
        await live.AckOkAsync(liveBatch);
        _time.Advance(TimeSpan.FromMilliseconds(40));
        var shadowBatch = shadow.PollOk();
        foreach (var d in shadowBatch.Where(d => d.KeyText() != Key(5)))
            await shadow.EmitResultAsync(d, d.Message.Key, Bytes(d.KeyText() == Key(3) ? "different" : d.Text() + "!"));
        await shadow.AckOkAsync(shadowBatch);

        var report = await CompareAsync();

        Assert.Equal(7, report.Matches);
        var mismatch = Assert.Single(report.Mismatches);
        Assert.Equal(("key-0003:0!", "different"), (Encoding.UTF8.GetString(mismatch.Live.Value!), Encoding.UTF8.GetString(mismatch.Shadow.Value!)));
        Assert.Equal("key-0005:0!", Encoding.UTF8.GetString(Assert.Single(report.Missing).Value!));
        Assert.Equal("key-0009:0!", Encoding.UTF8.GetString(Assert.Single(report.Extra).Value!));
        Assert.Equal(1, report.Duplicates);
        Assert.Equal(40, report.Latency.MedianMs);

        var action = (await _host.GroupActionsAsync()).Last();
        Assert.Equal((ReplayCodes.ShadowCompared, created.LiveGroupId, Operator), (action.ActionCode, action.GroupId, action.Actor));
        var row = await _host.DbAsync(db => db.ShadowComparisons.SingleAsync());
        Assert.Equal((7, 1, 1, 1, 1, 40L), (row.Matches, row.Mismatches, row.Missing, row.Extra, row.Duplicates, row.LatencyMedianMs));
    }

    [Fact]
    public async Task Headers_on_the_ignore_list_are_left_out_of_the_comparison_and_recorded()
    {
        await _host.CreateTopicAsync("orders", 1);
        await _host.CreateGroupAsync("pickers", topics: ["orders"]);
        await CreateShadowAsync();
        var live = await _host.JoinAsync("pickers");
        var shadow = await _host.JoinAsync("pickers-v2");
        await _host.PublishAsync("orders", [Message(0, 0), Message(1, 0)]);
        foreach (var (member, host) in new[] { (live, "live-1"), (shadow, "shadow-1") })
        {
            var batch = member.PollOk();
            foreach (var d in batch)
                await member.EmitResultAsync(d, d.Message.Key, Bytes("ok"), [new RecordHeader("host", Bytes(host)), new RecordHeader("v", Bytes("1"))]);
            await member.AckOkAsync(batch);
        }

        Assert.Equal(2, (await CompareAsync()).Mismatches.Count);
        Assert.Equal(2, (await CompareAsync("pickers-v2", "host")).Matches);
        Assert.Equal(["host"], await _host.DbAsync(db => db.ShadowComparisonIgnoredHeaders.Select(h => h.HeaderName).ToListAsync()));

        var bad = await _host.ShadowAsync(c => c.HandleAsync(new CompareShadow("pickers-v2", [""])));
        Assert.Equal(ShadowErrorCode.InvalidIgnoredHeaders, bad.Error.Code);
    }

    [Fact]
    public async Task A_shadow_may_publish_only_to_its_result_sink_and_may_not_send_commands_that_touch_its_live_group()
    {
        await _host.CreateTopicAsync("orders", 1);
        await _host.CreateTopicAsync("shipments", 1);
        await _host.CreateGroupAsync("pickers", topics: ["orders"]);
        var created = await CreateShadowAsync();
        var live = await _host.JoinAsync("pickers");
        var shadow = await _host.JoinAsync("pickers-v2");
        await _host.PublishAsync("orders", [Message(0, 0)]);

        Assert.False(Assert.Single(live.PollOk()).IsShadow);
        var delivery = Assert.Single(shadow.PollOk());
        Assert.True(delivery.IsShadow);
        Assert.True(shadow.IsShadow);

        var blocked = await shadow.PublishAsync("shipments", [new AppendRecord(Bytes("k"), Bytes("shipped"))]);
        Assert.Equal(ConsumerErrorCode.ShadowRefused, blocked.Error.Code);
        Assert.Equal(0, (await _host.TopicAsync("shipments")).Handles.Single().Log!.LogEndOffset); // nothing reached production
        Assert.True((await shadow.PublishAsync(created.ShadowResultTopic, [ResultRecords.Encode(new SourcePosition(Guid.Empty, Guid.Empty, 0), null, null, null, 0)])).IsSuccess);
        Assert.True((await live.PublishAsync("shipments", [new AppendRecord(Bytes("k"), Bytes("shipped"))])).IsSuccess);
        Assert.Equal(ConsumerErrorCode.PublishFailed, (await live.PublishAsync(created.LiveResultTopic, [new AppendRecord(null, null)])).Error.Code);

        var rewindLive = new RewindGroup("pickers", new SubscriptionTarget.Topic("orders"), new RewindTo.Earliest());
        var refused = await shadow.SendAsync(rewindLive, c => _host.RewindAsync((RewindGroup)c));
        Assert.Equal(ConsumerErrorCode.ShadowRefused, refused.Error.Code);
        var promote = await shadow.SendAsync(new PromoteShadow("pickers-v2"), c => _host.ShadowAsync(s => s.HandleAsync((PromoteShadow)c)));
        Assert.Equal(ConsumerErrorCode.ShadowRefused, promote.Error.Code);
        var own = await shadow.SendAsync(rewindLive with { Group = "pickers-v2" }, c => _host.RewindAsync((RewindGroup)c));
        Assert.True(own.IsSuccess && own.Value.IsSuccess);
        Assert.True((await live.SendAsync(rewindLive, c => _host.RewindAsync((RewindGroup)c))).Value.IsSuccess);

        var reserved = await shadow.EmitResultAsync(delivery, null, null, [new RecordHeader(ResultRecords.KeyHeader, null)]);
        Assert.Equal(ConsumerErrorCode.ReservedHeader, reserved.Error.Code);
    }

    [Fact]
    public async Task A_new_shadow_starts_at_latest_or_a_time_with_copies_of_the_live_subscriptions_and_retry_policies()
    {
        await _host.CreateTopicAsync("orders", 1);
        await _host.CreateGroupAsync("pickers", topics: ["orders"]);
        var policy = Crossdock.Messaging.Groups.Retries.RetryPolicy.Default with { MaxAttempts = 2 };
        Assert.True((await _host.GroupAsync(c => c.HandleAsync(new SetRetryPolicy("pickers", new SubscriptionTarget.Topic("orders"), policy)))).IsSuccess);
        await _host.PublishAsync("orders", [Message(0, 0)]);
        _time.Advance(TimeSpan.FromSeconds(10));
        await _host.PublishAsync("orders", [Message(1, 0)]);

        await CreateShadowAsync("pickers", "at-latest");
        await CreateShadowAsync("pickers", "at-time", startAt: GroupTestKit.Start.AddSeconds(5));
        await _host.PublishAsync("orders", [Message(2, 0)]);

        Assert.Equal(["key-0002:0"], (await (await _host.JoinAsync("at-latest")).DrainAsync()).Select(d => d.Text()));
        Assert.Equal(["key-0001:0", "key-0002:0"], (await (await _host.JoinAsync("at-time")).DrainAsync()).Select(d => d.Text()));
        var copied = Assert.Single((await _host.Get<GroupRegistry>().FindAsync("at-latest"))!.Subscriptions);
        Assert.Equal(("orders", 2), (copied.TopicName, copied.Retry.MaxAttempts));
        Assert.Equal(2, (await _host.DbAsync(db => db.ShadowCreations.ToListAsync())).Count);
        Assert.Equal(2, (await _host.DbAsync(db => db.StartPositions.ToListAsync())).Count);
    }

    [Fact]
    public async Task Shadow_commands_refuse_bad_names_and_DeleteGroup_refuses_shadows_and_live_groups_with_one()
    {
        await _host.CreateTopicAsync("orders", 1);
        await _host.CreateGroupAsync("pickers", topics: ["orders"]);
        await _host.CreateGroupAsync("other");
        await CreateShadowAsync();

        Assert.Equal(ShadowErrorCode.GroupNotFound, (await _host.ShadowAsync(c => c.HandleAsync(new CreateShadow("nobody", "x")))).Error.Code);
        Assert.Equal(ShadowErrorCode.GroupExists, (await _host.ShadowAsync(c => c.HandleAsync(new CreateShadow("pickers", "other")))).Error.Code);
        Assert.Equal(ShadowErrorCode.InvalidName, (await _host.ShadowAsync(c => c.HandleAsync(new CreateShadow("pickers", "bad name")))).Error.Code);
        Assert.Equal(ShadowErrorCode.LiveIsAShadow, (await _host.ShadowAsync(c => c.HandleAsync(new CreateShadow("pickers-v2", "v3")))).Error.Code);
        Assert.Equal(ShadowErrorCode.NotAShadow, (await _host.ShadowAsync(c => c.HandleAsync(new RemoveShadow("other")))).Error.Code);
        Assert.Equal(ShadowErrorCode.NotAShadow, (await _host.ShadowAsync(c => c.HandleAsync(new CompareShadow("other")))).Error.Code);
        Assert.Equal(ShadowErrorCode.InvalidDrainTimeout, (await _host.ShadowAsync(c => c.HandleAsync(new PromoteShadow("pickers-v2", TimeSpan.FromSeconds(-1))))).Error.Code);
        Assert.Equal(GroupErrorCode.HasShadow, (await _host.GroupAsync(c => c.HandleAsync(new DeleteGroup("pickers-v2")))).Error.Code);
        Assert.Equal(GroupErrorCode.HasShadow, (await _host.GroupAsync(c => c.HandleAsync(new DeleteGroup("pickers")))).Error.Code);
    }

    [Fact]
    public async Task RemoveShadow_refuses_while_it_has_members_then_removes_its_rows_sinks_queues_and_offsets_and_is_audited()
    {
        await _host.CreateTopicAsync("orders", 1);
        await _host.CreateGroupAsync("pickers", topics: ["orders"]);
        var created = await CreateShadowAsync();
        Assert.True((await _host.GroupAsync(c => c.HandleAsync(new SetRetryPolicy("pickers-v2", new SubscriptionTarget.Topic("orders"),
            Crossdock.Messaging.Groups.Retries.RetryPolicy.Default with { MaxAttempts = 1 })))).IsSuccess);
        await _host.PublishAsync("orders", [Message(0, 0), Message(1, 0)]);
        var shadow = await _host.JoinAsync("pickers-v2");
        foreach (var d in shadow.PollOk())
        {
            if (d.KeyText() == Key(0))
                await shadow.NackAsync(d, TimeSpan.Zero, "bad"); // the shadow's own dead letter
            else
                await shadow.AckOkAsync([d]);
        }

        Assert.Single(await _host.LettersAsync("pickers-v2", "orders"));
        Assert.Equal(ShadowErrorCode.HasMembers, (await _host.ShadowAsync(c => c.HandleAsync(new RemoveShadow("pickers-v2")))).Error.Code);
        shadow.Leave();

        var removed = await _host.ShadowOkAsync(c => c.HandleAsync(new RemoveShadow("pickers-v2")));

        Assert.Equal(created.ShadowGroupId, removed.ShadowGroupId);
        Assert.Null(await _host.Get<GroupRegistry>().FindAsync("pickers-v2"));
        Assert.Empty(await _host.DbAsync(db => db.ShadowGroups.ToListAsync()));
        Assert.Empty(await _host.DbAsync(db => db.ResultSinks.ToListAsync()));
        Assert.Empty(await _host.DbAsync(db => db.DeadLetterQueues.ToListAsync()));
        Assert.Null(await _host.Get<Broker.MessageBroker>().GetTopicAsync(created.ShadowResultTopic));
        Assert.Null(await _host.Get<Broker.MessageBroker>().GetTopicAsync(created.LiveResultTopic));
        Assert.Empty(_host.Get<GroupCoordinator>().Offsets.KeysOf(created.ShadowGroupId));
        var actions = await _host.GroupActionsAsync();
        Assert.Equal([ReplayCodes.ShadowCreated, ReplayCodes.ShadowRemoved], actions.Select(a => a.ActionCode)); // its start position went with it
        Assert.All(actions, a => Assert.Equal(created.LiveGroupId, a.GroupId));
        Assert.True((await _host.GroupAsync(c => c.HandleAsync(new DeleteGroup("pickers")))).IsSuccess); // no shadow left
    }

    [Fact]
    public void A_result_record_keeps_its_source_position_key_value_and_headers_and_a_null_key()
    {
        var source = new SourcePosition(Guid.CreateVersion7(), Guid.CreateVersion7(), 123_456_789_012);
        var record = ResultRecords.Encode(source, null, Bytes("v"), [new RecordHeader("a", Bytes("1")), new RecordHeader("b", null)], 42);
        Assert.Equal(ResultRecords.KeySize, record.Key!.Length);
        var stored = new LogRecord(7, record.Timestamp!.Value, record.Key, record.Value, record.Headers!);

        var result = ResultRecords.Decode(stored);

        Assert.Equal((source, (byte[]?)null, "v", 42L), (result.Source, result.Key, Encoding.UTF8.GetString(result.Value!), result.EmittedAtMs));
        Assert.Equal(["a", "b"], result.Headers.Select(h => h.Key));
        Assert.False(ResultRecords.HeadersAllowed([new RecordHeader("__result.x", null)]));
        Assert.Throws<LogCorruptionException>(() => ResultRecords.DecodeKey(record.Key[..40]));
    }
}
