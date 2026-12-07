using Crossdock.Messaging.Data.Entities;
using Crossdock.Messaging.Groups;
using Crossdock.Messaging.Groups.DeadLetters;
using Crossdock.Messaging.Groups.Offsets;
using Crossdock.Messaging.Groups.Replay;
using Crossdock.Messaging.Groups.Retries;
using Crossdock.Messaging.Groups.Shadows;
using Microsoft.EntityFrameworkCore;
using Microsoft.Extensions.Time.Testing;
using static Crossdock.Messaging.Tests.Groups.ReplayTestKit;
using static Crossdock.Messaging.Tests.TopicTestKit;

namespace Crossdock.Messaging.Tests.Groups;

/// <summary>
/// MSG 6 promotion: the shadow takes over the live group's name, settings, retry policies and dead-letter queues, continues
/// from the live group's committed offsets and acks with its parks and open dead letters, after a drain (or, at the timeout,
/// revoked leases delivered again), so no message is skipped or processed twice; audited, with the retired group's audit kept.
/// </summary>
public sealed class PromotionTests : IAsyncLifetime
{
    private readonly FakeTimeProvider _time = new(GroupTestKit.Start);
    private readonly List<MessagingTestHost> _hosts = [];
    private MessagingTestHost _host = null!;

    public async Task InitializeAsync() => _host = await StartAsync();

    public async Task DisposeAsync()
    {
        for (var i = _hosts.Count - 1; i >= 0; i--)
            await _hosts[i].DisposeAsync();
    }

    private async Task<MessagingTestHost> StartAsync(MessagingTestHost? reuse = null)
    {
        var host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { Time = _time, Jitter = FixedJitter.None, BackgroundServices = false, Reuse = reuse });
        _hosts.Add(host);
        return host;
    }

    private static readonly ConsumerGroupSettings LiveSettings = new() { VisibilityTimeoutMs = 20_000, MaxKeysInFlight = 77 };

    /// <summary>A live group "pickers" reading "orders" (2 partitions) with its own settings and policy, and a shadow "pickers-v2".</summary>
    private async Task<ShadowCreated> SetupAsync(int maxAttempts = 1)
    {
        await _host.CreateTopicAsync("orders", 2);
        await _host.CreateGroupAsync("pickers", LiveSettings, topics: ["orders"]);
        Assert.True((await _host.GroupAsync(c => c.HandleAsync(new SetRetryPolicy("pickers", new SubscriptionTarget.Topic("orders"), RetryPolicy.Default with { MaxAttempts = maxAttempts })))).IsSuccess);
        return await _host.ShadowOkAsync(c => c.HandleAsync(new CreateShadow("pickers", "pickers-v2", Settings: new ConsumerGroupSettings { MaxKeysInFlight = 5 })));
    }

    private Task<ShadowPromoted> PromoteAsync(TimeSpan? drain = null) =>
        _host.ShadowOkAsync(c => c.HandleAsync(new PromoteShadow("pickers-v2", drain)), actor: "ops:carol");

    [Fact]
    public async Task The_promoted_shadow_takes_the_live_name_settings_policies_and_dead_letter_queues_and_continues_with_no_skip_or_duplicate()
    {
        var created = await SetupAsync();
        await _host.PublishAsync("orders", [.. Enumerable.Range(0, 3).SelectMany(seq => Enumerable.Range(0, 20).Select(k => Message(k, seq)))]);
        var live = await _host.JoinAsync("pickers");
        var shadow = await _host.JoinAsync("pickers-v2");
        await shadow.DrainAsync(); // the shadow started at latest: nothing
        // Live: key 0's first message is dead-lettered (key 0 parked); 30 others are processed, some above gaps (acked ranges).
        var processed = new List<(Guid, long)>();
        var batch = live.PollOk();
        foreach (var d in batch.Where(d => d.KeyText() == Key(0)))
            await live.NackAsync(d, TimeSpan.Zero, "bad");
        var acked = batch.Where(d => d.KeyText() != Key(0)).Where((_, i) => i % 2 == 0).ToList();
        await live.AckOkAsync(acked);
        processed.AddRange(acked.Select(d => (d.PartitionId, d.Offset)));
        var letter = Assert.Single(await _host.LettersAsync("pickers", "orders"));

        var promoted = await PromoteAsync(TimeSpan.Zero);

        Assert.Equal((created.ShadowGroupId, "pickers", created.LiveGroupId), (promoted.GroupId, promoted.Name, promoted.RetiredLiveGroupId));
        var definition = (await _host.Get<GroupRegistry>().FindAsync("pickers"))!;
        Assert.Equal(created.ShadowGroupId, definition.Id);
        Assert.Equal(LiveSettings, definition.Settings);
        Assert.Equal(1, Assert.Single(definition.Subscriptions).Retry.MaxAttempts);
        Assert.Null(await _host.Get<GroupRegistry>().FindAsync("pickers-v2"));
        Assert.Null(await _host.Get<GroupRegistry>().FindAsync(created.LiveGroupId));
        Assert.Equal(letter.Id, Assert.Single(await _host.LettersAsync("pickers", "orders")).Id); // the live DLQ, now the promoted group's
        Assert.Equal(ConsumerErrorCode.MemberGone, live.Poll().Error.Code);
        Assert.Equal(ConsumerErrorCode.MemberGone, shadow.Poll().Error.Code);
        Assert.Equal(promoted.LeasesRevoked, batch.Count - acked.Count - 1); // what live still held went back

        var next = await _host.JoinAsync("pickers");
        var after = await next.DrainAsync();
        processed.AddRange(after.Select(d => (d.PartitionId, d.Offset)));
        Assert.DoesNotContain(after, d => d.KeyText() == Key(0)); // still parked
        Assert.Equal(processed.Count, processed.Distinct().Count()); // nothing twice
        Assert.Equal(57, processed.Count); // everything but key 0's three messages

        await _host.RedriveAsync("pickers", "orders", DeadLetterFilter.All);
        Assert.Equal(["key-0000:0", "key-0000:1", "key-0000:2"], (await next.DrainAsync()).Select(d => d.Text()));
    }

    [Fact]
    public async Task A_promotion_drains_the_live_group_so_what_a_member_acks_meanwhile_is_not_delivered_again()
    {
        await SetupAsync();
        await _host.PublishAsync("orders", [.. Enumerable.Range(0, 10).Select(k => Message(k, 0))]);
        var live = await _host.JoinAsync("pickers");
        var held = live.PollOk();
        Assert.Equal(10, held.Count);

        var promotion = PromoteAsync(TimeSpan.FromMinutes(5));
        await Task.Delay(50);
        Assert.False(promotion.IsCompleted); // waiting for the held leases
        Assert.Empty(live.PollOk()); // nothing new while draining
        await live.AckOkAsync(held);
        var promoted = await promotion;

        Assert.Equal(0, promoted.LeasesRevoked);
        Assert.Empty(await (await _host.JoinAsync("pickers")).DrainAsync());
    }

    [Fact]
    public async Task At_the_drain_timeout_the_leases_still_out_are_revoked_and_delivered_again_by_the_promoted_group()
    {
        await SetupAsync();
        await _host.PublishAsync("orders", [.. Enumerable.Range(0, 10).Select(k => Message(k, 0))]);
        var live = await _host.JoinAsync("pickers");
        var held = live.PollOk();
        await live.AckOkAsync(held.Take(4).ToList());

        var promotion = PromoteAsync(); // the live group's visibility timeout: 20 s
        await Task.Delay(50);
        Assert.False(promotion.IsCompleted);
        _time.Advance(TimeSpan.FromSeconds(21));
        var promoted = await promotion;

        Assert.Equal(6, promoted.LeasesRevoked);
        Assert.Equal(ConsumerErrorCode.MemberGone, (await live.AckAsync(held[5])).Error.Code); // a late ack is refused
        var again = await (await _host.JoinAsync("pickers")).DrainAsync();
        Assert.Equal(held.Skip(4).Select(d => (d.PartitionId, d.Offset)).Order(), again.Select(d => (d.PartitionId, d.Offset)).Order());
        var row = await _host.DbAsync(db => db.Promotions.SingleAsync());
        Assert.Equal((20_000L, 6), (row.DrainTimeoutMs, row.LeasesRevoked));
    }

    [Fact]
    public async Task A_promotion_is_audited_and_the_retired_live_group_keeps_its_audit()
    {
        var created = await SetupAsync();
        await _host.PublishAsync("orders", [Message(0, 0)]);
        await (await _host.JoinAsync("pickers")).DrainAsync();
        await _host.RewindOkAsync("pickers", "orders", new RewindTo.Latest());

        var promoted = await PromoteAsync(TimeSpan.Zero);

        var actions = await _host.GroupActionsAsync();
        var promotion = actions.Single(a => a.ActionCode == ReplayCodes.Promoted);
        Assert.Equal((promoted.ActionId, created.ShadowGroupId, "ops:carol"), (promotion.Id, promotion.GroupId, promotion.Actor));
        var row = await _host.DbAsync(db => db.Promotions.SingleAsync());
        Assert.Equal((created.ShadowGroupId, created.LiveGroupId), (row.ShadowGroupId, row.RetiredLiveGroupId));
        Assert.Contains(actions, a => a.ActionCode == ReplayCodes.Rewound && a.GroupId == created.LiveGroupId); // kept
        Assert.Contains(actions, a => a.ActionCode == ReplayCodes.ShadowCreated && a.GroupId == created.LiveGroupId);
        Assert.Empty(await _host.DbAsync(db => db.ShadowGroups.ToListAsync()));
        Assert.Empty(await _host.DbAsync(db => db.ResultSinks.ToListAsync()));
        Assert.Empty(_host.Get<GroupCoordinator>().Offsets.Markers(OffsetRecord.PromotionType));
        Assert.Empty(_host.Get<GroupCoordinator>().Offsets.KeysOf(created.LiveGroupId));

        // Deleting the promoted group later removes its audit and the retired group's.
        var deleted = await _host.GroupAsync(c => c.HandleAsync(new DeleteGroup("pickers")));
        Assert.True(deleted.IsSuccess, deleted.IsFailure ? deleted.Error.Message : null);
        Assert.Empty(await _host.GroupActionsAsync());
    }

    [Fact]
    public async Task A_promotion_marker_left_by_a_crash_finishes_the_database_step_at_startup()
    {
        var created = await SetupAsync();
        await _host.PublishAsync("orders", [.. Enumerable.Range(0, 10).Select(k => Message(k, 0))]);
        var live = await _host.JoinAsync("pickers");
        await live.AckOkAsync(live.PollOk().Take(5).ToList());
        live.Leave();
        // Write the switch and its marker by hand, as a promotion killed before its database step leaves them.
        var offsets = _host.Get<GroupCoordinator>().Offsets;
        var marker = new PromotionMarker(Guid.CreateVersion7(), "ops:carol", _time.GetUtcNow().ToUnixTimeMilliseconds(), created.ShadowGroupId, created.LiveGroupId, 0, 0);
        var batch = new List<OffsetWrite>();
        foreach (var key in offsets.KeysOf(created.LiveGroupId))
        {
            batch.Add(new OffsetWrite(key with { GroupId = created.ShadowGroupId }, offsets.Get(key), offsets.VersionOf(key with { GroupId = created.ShadowGroupId }) + 1));
            batch.Add(new OffsetWrite(key, null, offsets.VersionOf(key) + 1));
        }

        batch.Add(OffsetWrite.ForMarker(marker.Key, ReplayMarkers.Encode(marker), 1));
        await offsets.WriteAtomicallyAsync(batch);
        await _host.StopAsync();

        _host = await StartAsync(_hosts[0]);
        var again = await (await _host.JoinAsync("pickers")).DrainAsync(); // the join waits for the reconciliation

        Assert.Equal(created.ShadowGroupId, (await _host.Get<GroupRegistry>().FindAsync("pickers"))!.Id);
        Assert.Equal(5, again.Count);
        Assert.Single(await _host.DbAsync(db => db.Promotions.ToListAsync()));
        Assert.Empty(_host.Get<GroupCoordinator>().Offsets.Markers(OffsetRecord.PromotionType));
    }

    [Fact]
    public async Task A_promotion_is_refused_while_the_live_group_has_another_shadow()
    {
        await SetupAsync();
        await _host.ShadowOkAsync(c => c.HandleAsync(new CreateShadow("pickers", "pickers-v3")));
        var refused = await _host.ShadowAsync(c => c.HandleAsync(new PromoteShadow("pickers-v2")));
        Assert.Equal(ShadowErrorCode.OtherShadows, refused.Error.Code);
    }
}
