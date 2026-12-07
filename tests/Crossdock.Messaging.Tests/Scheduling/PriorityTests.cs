using System.Globalization;
using System.Text;
using Crossdock.Messaging.Exchanges;
using Crossdock.Messaging.Groups;
using Crossdock.Messaging.Groups.DeadLetters;
using Crossdock.Messaging.Groups.Priority;
using Crossdock.Messaging.Groups.Replay;
using Crossdock.Messaging.Groups.Shadows;
using Crossdock.Messaging.Scheduling;
using Crossdock.Messaging.Tests.Groups;
using Microsoft.EntityFrameworkCore;
using Microsoft.Extensions.Time.Testing;
using static Crossdock.Messaging.Tests.Scheduling.SchedulingTestKit;

namespace Crossdock.Messaging.Tests.Scheduling;

/// <summary>
/// MSG 7 priority lanes on MSG 3 queues: three lanes served by smooth weighted round robin (4:2:1 by default, configurable),
/// with a proved fairness bound, and never overtaking within a key.
/// </summary>
public sealed class PriorityTests : IAsyncLifetime
{
    private readonly FakeTimeProvider _time = new(Start);
    private MessagingTestHost _host = null!;

    public async Task InitializeAsync() =>
        _host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { Time = _time, Jitter = FixedJitter.Full, BackgroundServices = false });

    public async Task DisposeAsync() => await _host.DisposeAsync();

    private async Task DeclareAsync(string queue, LaneWeights? lanes)
    {
        var declared = await _host.ExchangeAsync(c => c.HandleAsync(new DeclareQueue(queue, Config: TestConfigs.Small(), Lanes: lanes)));
        Assert.True(declared.IsSuccess, declared.IsFailure ? declared.Error.Message : null);
    }

    private async Task PublishAsync(string queue, string value, string key, PriorityLane? lane)
    {
        var routed = await _host.ExchangeAsync(c => c.HandleAsync(new PublishToExchange("", queue, Text(value, key), Lane: lane)));
        Assert.True(routed.IsSuccess, routed.IsFailure ? routed.Error.Message : null);
    }

    /// <summary>A backlog of <paramref name="perLane"/> messages in each lane, every message with its own key.</summary>
    private async Task BacklogAsync(string queue, int perLane)
    {
        for (var i = 0; i < perLane; i++)
        {
            foreach (var lane in new[] { PriorityLane.Low, PriorityLane.Normal, PriorityLane.High })
            {
                var name = LaneName(lane) + i.ToString("D3", CultureInfo.InvariantCulture);
                await PublishAsync(queue, name, name, lane);
            }
        }
    }

    private static string LaneName(PriorityLane lane) => lane switch { PriorityLane.High => "H", PriorityLane.Normal => "N", _ => "L" };

    private static char LaneOf(GroupDelivery delivery) => delivery.Text()[0];

    /// <summary>Polls one message at a time and acks it, until nothing is left; returns the lanes served, in order.</summary>
    private static async Task<string> ServeOneByOneAsync(GroupMember member)
    {
        var served = new StringBuilder();
        while (member.PollOk(max: 1) is [var delivery])
        {
            served.Append(LaneOf(delivery));
            await member.AckOkAsync([delivery]);
        }

        return served.ToString();
    }

    // ---- Done when ----

    [Fact]
    public async Task Done_when_with_a_backlog_in_every_lane_high_is_served_first_and_low_within_the_fairness_bound()
    {
        const int perLane = 70;
        await DeclareAsync("picks", LaneWeights.Default);
        await _host.CreateGroupAsync("pickers", queues: ["picks"]);
        await BacklogAsync("picks", perLane);

        var served = await ServeOneByOneAsync(await _host.JoinAsync("pickers"));

        Assert.Equal(3 * perLane, served.Length);
        Assert.StartsWith("HNHLHNH", served, StringComparison.Ordinal); // the 4:2:1 cycle
        // While every lane has a backlog, every 7 consecutive deliveries are exactly 4 high, 2 normal and 1 low.
        var allBacklogged = served.LastIndexOf('H') + 1;
        for (var start = 0; start + 7 <= allBacklogged; start++)
        {
            var window = served.Substring(start, 7);
            Assert.Equal((4, 2, 1), (window.Count(c => c == 'H'), window.Count(c => c == 'N'), window.Count(c => c == 'L')));
        }

        // High is served first, then normal, then low; low is never kept waiting for more than 6 deliveries in a row.
        Assert.True(served.LastIndexOf('H') < served.LastIndexOf('N') && served.LastIndexOf('N') < served.LastIndexOf('L'), served);
        var lowGaps = served.Split('L').SkipLast(1).Select(gap => gap.Length).ToList();
        Assert.True(lowGaps.Max() <= 6, $"low waited {lowGaps.Max()} deliveries in a row");
        Assert.Equal(122, served.LastIndexOf('H') + 1); // 70 highs at 4 in 7: 17 full cycles, then H N H
        Assert.Equal(17, served[..122].Count(c => c == 'L')); // low got its 1 in 7 meanwhile
    }

    // ---- Weights ----

    [Fact]
    public async Task Weights_are_configurable_on_DeclareQueue_and_ChangeQueue_and_lanes_cannot_be_turned_on_or_off()
    {
        await DeclareAsync("even", new LaneWeights(1, 1, 1));
        await _host.CreateGroupAsync("g", queues: ["even"]);
        await BacklogAsync("even", 10);
        var member = await _host.JoinAsync("g");
        var first = new StringBuilder();
        for (var i = 0; i < 6; i++)
        {
            var delivery = Assert.Single(member.PollOk(max: 1));
            first.Append(LaneOf(delivery));
            await member.AckOkAsync([delivery]);
        }

        Assert.Equal("HNLHNL", first.ToString());

        var changed = await _host.ExchangeAsync(c => c.HandleAsync(new ChangeQueue("even", Lanes: new LaneWeights(1, 1, 5))));
        Assert.True(changed.IsSuccess);
        Assert.Equal(new LaneWeights(1, 1, 5), changed.Value.Lanes);
        var rest = await ServeOneByOneAsync(member);
        Assert.Equal(5, rest[..7].Count(c => c == 'L')); // the new weights apply from the next poll
        await using (var scope = _host.Scope())
        {
            var row = await scope.Db().QueueLanes.AsNoTracking().SingleAsync();
            Assert.Equal((1, 1, 5), (row.HighWeight, row.NormalWeight, row.LowWeight));
        }

        await DeclareAsync("plain", null);
        Assert.Equal(ExchangeErrorCode.LanesFixed, (await _host.ExchangeAsync(c => c.HandleAsync(new ChangeQueue("plain", Lanes: LaneWeights.Default)))).Error.Code);
        Assert.Equal(ExchangeErrorCode.InvalidLanes, (await _host.ExchangeAsync(c => c.HandleAsync(new ChangeQueue("even", Lanes: new LaneWeights(0, 1, 1))))).Error.Code);
        Assert.Equal(ExchangeErrorCode.InvalidLanes, (await _host.ExchangeAsync(c => c.HandleAsync(new DeclareQueue("bad", Lanes: new LaneWeights(1, 101, 1))))).Error.Code);
        Assert.Equal(ExchangeErrorCode.QueueNotFound, (await _host.ExchangeAsync(c => c.HandleAsync(new ChangeQueue("missing", Lanes: LaneWeights.Default)))).Error.Code);
        Assert.Equal(ExchangeErrorCode.AlreadyExists, (await _host.ExchangeAsync(c => c.HandleAsync(new DeclareQueue("plain", Config: TestConfigs.Small(), Lanes: LaneWeights.Default)))).Error.Code);
        Assert.True((await _host.ExchangeAsync(c => c.HandleAsync(new DeclareQueue("even", Config: TestConfigs.Small(), Lanes: new LaneWeights(1, 1, 5))))).IsSuccess); // the same again

        Assert.True((await _host.ExchangeAsync(c => c.HandleAsync(new DeleteQueue("even")))).IsSuccess);
        await using var read = _host.Scope();
        Assert.Empty(await read.Db().QueueLanes.AsNoTracking().ToListAsync());
    }

    // ---- Per-key order ----

    [Fact]
    public async Task Priority_never_overtakes_within_a_key_a_high_message_waits_behind_its_key_s_earlier_normal_one()
    {
        await DeclareAsync("picks", LaneWeights.Default);
        await _host.CreateGroupAsync("g", queues: ["picks"]);
        await PublishAsync("picks", "order-7 normal", "order-7", PriorityLane.Normal);
        await PublishAsync("picks", "order-7 high", "order-7", PriorityLane.High);
        await PublishAsync("picks", "order-1 high", "order-1", PriorityLane.High);
        await PublishAsync("picks", "order-2 high", "order-2", PriorityLane.High);
        var member = await _host.JoinAsync("g");

        var first = member.PollOk();
        Assert.Equal(["order-1 high", "order-7 normal", "order-2 high"], first.Select(d => d.Text())); // order-7's high is not ready
        await member.AckOkAsync(first);
        Assert.Equal(["order-7 high"], member.PollOk().Select(d => d.Text()));
    }

    // ---- With retries, parks, rewind and shadows ----

    [Fact]
    public async Task A_retried_message_keeps_its_lane()
    {
        await DeclareAsync("picks", LaneWeights.Default);
        await _host.CreateGroupAsync("g", queues: ["picks"]);
        await PublishAsync("picks", "H-retry", "h", PriorityLane.High);
        for (var i = 0; i < 6; i++)
            await PublishAsync("picks", "L" + i.ToString(CultureInfo.InvariantCulture), "l" + i.ToString(CultureInfo.InvariantCulture), PriorityLane.Low);
        var member = await _host.JoinAsync("g");

        var high = Assert.Single(member.PollOk(max: 1));
        Assert.True((await member.NackAsync(high, TimeSpan.Zero, "busy")).IsSuccess);
        var again = Assert.Single(member.PollOk(max: 1));
        Assert.Equal(("H-retry", 2), (again.Text(), again.Attempt)); // still high: ahead of the low backlog
    }

    [Fact]
    public async Task A_parked_high_key_does_not_hold_up_the_other_lanes()
    {
        await DeclareAsync("picks", LaneWeights.Default);
        await _host.CreateGroupAsync("g", queues: ["picks"]);
        await PublishAsync("picks", "H-poison", "bad", PriorityLane.High);
        await PublishAsync("picks", "H-held", "bad", PriorityLane.High);
        for (var i = 0; i < 4; i++)
            await PublishAsync("picks", "N" + i.ToString(CultureInfo.InvariantCulture), "n" + i.ToString(CultureInfo.InvariantCulture), PriorityLane.Normal);
        var member = await _host.JoinAsync("g");
        var processed = new List<string>();
        for (var round = 0; round < 20; round++)
        {
            foreach (var delivery in member.PollOk())
            {
                if (delivery.KeyText() == "bad")
                {
                    Assert.True((await member.NackAsync(delivery, TimeSpan.Zero, "bad")).IsSuccess);
                }
                else
                {
                    processed.Add(delivery.Text());
                    await member.AckOkAsync([delivery]);
                }
            }
        }

        await _host.Get<GroupCoordinator>().Running.Single().PumpDeadLettersAsync();
        Assert.Equal(["N0", "N1", "N2", "N3"], processed);
        var letter = Assert.Single(await _host.DlqOkAsync(c => c.HandleAsync(new ListDeadLetters("g", DeadLetterTarget.Queue("picks")))));
        Assert.Equal("H-poison", Encoding.UTF8.GetString(letter.Original.Value!));
        Assert.Single(_host.Get<GroupCoordinator>().Running.Single().Parked);
    }

    [Fact]
    public async Task A_rewind_delivers_the_queue_again_by_lane()
    {
        await DeclareAsync("picks", LaneWeights.Default);
        await _host.CreateGroupAsync("g", queues: ["picks"]);
        await BacklogAsync("picks", 7);
        var member = await _host.JoinAsync("g");
        Assert.Equal(21, (await ServeOneByOneAsync(member)).Length);

        var rewound = await _host.RewindAsync(new RewindGroup("g", new SubscriptionTarget.Queue("picks"), new RewindTo.Earliest()));
        Assert.True(rewound.IsSuccess, rewound.IsFailure ? rewound.Error.Message : null);
        var again = await ServeOneByOneAsync(member);

        Assert.Equal(21, again.Length);
        Assert.Equal((4, 2, 1), (again[..7].Count(c => c == 'H'), again[..7].Count(c => c == 'N'), again[..7].Count(c => c == 'L')));
    }

    [Fact]
    public async Task A_shadow_group_on_a_queue_with_lanes_is_served_by_lane_too()
    {
        await DeclareAsync("picks", LaneWeights.Default);
        await _host.CreateGroupAsync("live", queues: ["picks"]);
        await _host.ShadowOkAsync(c => c.HandleAsync(new CreateShadow("live", "live-v2")));
        await BacklogAsync("picks", 7);

        var served = await ServeOneByOneAsync(await _host.JoinAsync("live-v2"));

        Assert.Equal(21, served.Length);
        Assert.Equal("HNHLHNH", served[..7]);
    }
}
