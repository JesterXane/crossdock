using Crossdock.Messaging.Broker;
using Crossdock.Messaging.Data.Entities;
using Crossdock.Messaging.Exchanges;
using Crossdock.Messaging.Groups.Priority;
using Crossdock.Messaging.Scheduling;
using Crossdock.Messaging.Storage;
using Microsoft.Extensions.DependencyInjection;
using Microsoft.Extensions.DependencyInjection.Extensions;
using Microsoft.Extensions.Time.Testing;
using static Crossdock.Messaging.Tests.Scheduling.SchedulingTestKit;

namespace Crossdock.Messaging.Tests.Scheduling;

/// <summary>
/// A release that fails part-way and is retried in the same process (no restart): the retry searches each target for the
/// release marker of the intents already written, as startup recovery does, so every message is published exactly once.
/// </summary>
public sealed class ReleaseRetryTests : IAsyncLifetime
{
    private readonly FakeTimeProvider _time = new(Start);
    private readonly FailingProbe _probe = new();
    private MessagingTestHost _host = null!;

    public async Task InitializeAsync() =>
        _host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions
        {
            Time = _time,
            BackgroundServices = false,
            Services = services => services.Replace(ServiceDescriptor.Singleton<ISchedulingProbe>(_probe)),
        });

    public async Task DisposeAsync() => await _host.DisposeAsync();

    /// <summary>Waits for the failed attempt, then moves the clock past the retry delay and waits for the retry.</summary>
    private async Task ReleaseWithRetryAsync()
    {
        await _host.SettleAsync();
        _time.Advance(MessageScheduler.RetryDelay);
        await _host.SettleAsync();
    }

    private static int Released(IEnumerable<LogRecord> records) => records.Count(r => DelayFormat.ReleasedFromOf(r.Headers) is not null);

    [Fact]
    public async Task The_tombstone_append_failing_once_after_the_publish_does_not_publish_the_message_again_on_the_retry()
    {
        await _host.CreateTopicAsync("shipments", 1);
        _probe.FailOnce(ISchedulingProbe.ReleasePublished); // as if the tombstone append threw after a successful publish
        var scheduled = await _host.ScheduleAsync(new ScheduleTarget.Topic("shipments"), Text("ship order 1"), new DeliveryTime.After(TimeSpan.Zero));

        await ReleaseWithRetryAsync();

        Assert.Equal(1, _probe.Failures);
        var scheduler = _host.Scheduler();
        Assert.Equal(1, Released((await _host.TopicAsync("shipments")).Records())); // exactly once
        Assert.Equal((1L, 1L, 0), (scheduler.Released, scheduler.RecoveredFromMarker, scheduler.PendingCount));
        var audit = await _host.ScheduleAuditAsync();
        Assert.Equal([ScheduleCodes.Scheduled, ScheduleCodes.Released], audit.Select(a => a.Action.ActionCode));
        Assert.Null(audit[1].Failure);
        Assert.Equal(ScheduleState.Released, (await _host.InspectAsync(scheduled.ScheduleId)).State);
        Assert.Equal(SchedulingErrorCode.AlreadyReleased, (await _host.CancelAsync(scheduled.ScheduleId)).Error.Code);
    }

    [Fact]
    public async Task An_exchange_publish_failing_once_after_others_in_the_batch_succeeded_publishes_every_message_exactly_once()
    {
        await _host.CreateTopicAsync("shipments", 1);
        await _host.DeclareQueueAsync("picks");
        // One batch: a topic message (published first), then two queue messages through the default exchange; the second
        // exchange publish throws once, after the topic message and the first queue message are published.
        _probe.FailOnce(ISchedulingProbe.ReleaseExchangePublishing, occurrence: 2);
        await _host.ScheduleAsync(new ScheduleTarget.Topic("shipments"), Text("to the topic"), new DeliveryTime.At(AtTick(1)));
        await _host.ScheduleAsync(new ScheduleTarget.Queue("picks"), Text("to the queue 1"), new DeliveryTime.At(AtTick(1)));
        await _host.ScheduleAsync(new ScheduleTarget.Queue("picks"), Text("to the queue 2"), new DeliveryTime.At(AtTick(1)));
        _time.Advance(Tick);

        await ReleaseWithRetryAsync();

        Assert.Equal(1, _probe.Failures);
        var scheduler = _host.Scheduler();
        Assert.Equal(1, Released((await _host.TopicAsync("shipments")).Records()));
        var stored = (await _host.TopicAsync(ExchangeNames.ExchangeTopic(""))).Records().Where(r => DelayFormat.ReleasedFromOf(r.Headers) is not null).ToList();
        Assert.Equal(["to the queue 1", "to the queue 2"], stored.Select(r => r.Value()).Order(StringComparer.Ordinal)); // each stored once
        Assert.Equal(2, (await _host.TopicAsync(ExchangeNames.QueueTopic("picks"))).Records().Count); // one pointer each
        Assert.Equal((3L, 2L, 0), (scheduler.Released, scheduler.RecoveredFromMarker, scheduler.PendingCount)); // two found by their markers
        var audit = await _host.ScheduleAuditAsync();
        Assert.Equal(3, audit.Count(a => a.Action.ActionCode == ScheduleCodes.Released && a.Failure is null));
    }

    [Fact]
    public async Task A_cancel_after_a_failed_attempt_that_published_nothing_wins_and_the_retry_publishes_nothing()
    {
        await _host.CreateTopicAsync("shipments", 1);
        _probe.FailOnce(ISchedulingProbe.ReleaseIntended); // the intent is written, nothing is published
        var scheduled = await _host.ScheduleAsync(new ScheduleTarget.Topic("shipments"), Text("ship order 2"), new DeliveryTime.At(AtTick(1)));
        _time.Advance(Tick); // the timer starts the release; it fails, and the retry waits for the clock
        for (var waited = 0; _probe.Failures == 0 && waited < 30_000; waited += 10)
            await Task.Delay(10);
        Assert.Equal(1, _probe.Failures);

        var cancelled = await _host.CancelAsync(scheduled.ScheduleId); // the marker is not in the target: the cancel wins
        Assert.True(cancelled.IsSuccess);
        _time.Advance(MessageScheduler.RetryDelay);
        await _host.SettleAsync();

        Assert.Equal(0, Released((await _host.TopicAsync("shipments")).Records()));
        Assert.Equal((0L, 0L), (_host.Scheduler().Released, _host.Scheduler().RecoveredFromMarker));
    }

    /// <summary>Throws an I/O error once, at the named point's chosen occurrence, as a failing disk would.</summary>
    private sealed class FailingProbe : ISchedulingProbe
    {
        private readonly Lock _lock = new();
        private string? _point;
        private int _occurrence;
        private int _seen;

        public int Failures { get; private set; }

        public void FailOnce(string point, int occurrence = 1)
        {
            lock (_lock)
                (_point, _occurrence, _seen) = (point, occurrence, 0);
        }

        public Task ReachedAsync(string point, CancellationToken cancellationToken = default)
        {
            lock (_lock)
            {
                if (point != _point || ++_seen != _occurrence)
                    return Task.CompletedTask;
                _point = null;
                Failures++;
            }

            throw new IOException($"Injected failure at {point}.");
        }
    }
}

/// <summary>The broker's ids (MSG 7) sort in the order they were made, also within one millisecond of a clock that does not move.</summary>
public sealed class BrokerIdsTests
{
    [Fact]
    public void Ids_made_within_one_fake_millisecond_sort_strictly_increasing_and_a_later_millisecond_sorts_after_them()
    {
        var time = new FakeTimeProvider(Start);
        var ids = new List<Guid>();
        for (var i = 0; i < 5_000; i++) // more than the 4,096 the 12-bit counter holds in one millisecond
            ids.Add(BrokerIds.New(time));
        time.Advance(TimeSpan.FromMilliseconds(1));
        for (var i = 0; i < 10; i++)
            ids.Add(BrokerIds.New(time));

        for (var i = 1; i < ids.Count; i++)
        {
            Assert.True(ids[i - 1].CompareTo(ids[i]) < 0, $"id {i} does not sort after id {i - 1} by Guid.CompareTo");
            Assert.True(string.CompareOrdinal(ids[i - 1].ToString("N"), ids[i].ToString("N")) < 0, $"id {i} does not sort after id {i - 1} as text");
        }

        Assert.All(ids, id => Assert.Equal(7, id.Version));
        Assert.True(ids.Distinct().Count() == ids.Count);
    }
}

/// <summary>
/// Why LaneScheduler serves a precomputed cycle with a cursor instead of running smooth weighted round robin over the ready
/// lanes: the plain algorithm, with lanes emptying and refilling, can make low wait 8 deliveries while it has a message ready;
/// LaneScheduler's bound is 6 for 4:2:1.
/// </summary>
public sealed class LaneFairnessReferenceTests
{
    /// <summary>
    /// The reference model (test code only): nginx's smooth weighted round robin where only the ready lanes gain their weight
    /// and the total subtracted is that of the ready lanes. Ties go to the higher priority lane.
    /// </summary>
    private sealed class ReadyOnlySmoothRoundRobin(int[] weights)
    {
        private readonly long[] _current = new long[weights.Length];

        public int Next(bool[] ready)
        {
            var best = -1;
            long total = 0;
            for (var lane = 0; lane < weights.Length; lane++)
            {
                if (!ready[lane])
                    continue;
                _current[lane] += weights[lane];
                total += weights[lane];
                if (best < 0 || _current[lane] > _current[best])
                    best = lane;
            }

            _current[best] -= total;
            return best;
        }
    }

    private static LaneSet ToSet(bool[] ready) =>
        (ready[0] ? LaneSet.High : LaneSet.None) | (ready[1] ? LaneSet.Normal : LaneSet.None) | (ready[2] ? LaneSet.Low : LaneSet.None);

    /// <summary>The longest run of deliveries, while low had a message ready, that were not low.</summary>
    private static int LongestLowWait(IReadOnlyList<bool[]> readiness, IReadOnlyList<int> picks)
    {
        int longest = 0, run = 0;
        for (var i = 0; i < picks.Count; i++)
        {
            run = picks[i] == 2 || !readiness[i][2] ? 0 : run + 1;
            longest = Math.Max(longest, run);
        }

        return longest;
    }

    [Fact]
    public void Plain_smooth_round_robin_over_the_ready_lanes_lets_low_wait_8_deliveries_where_LaneScheduler_keeps_it_within_6()
    {
        bool[] hl = [true, false, true], all = [true, true, true], nl = [false, true, true];
        // Low has a message ready at every step; normal empties and refills twice, high once.
        bool[][] readiness = [hl, hl, all, all, all, all, all, hl, nl, all, all];

        var reference = new ReadyOnlySmoothRoundRobin([4, 2, 1]);
        var referencePicks = readiness.Select(reference.Next).ToList();
        var scheduler = new LaneScheduler(new LaneCycle(LaneWeights.Default));
        var schedulerPicks = readiness.Select(r => (int)scheduler.Next(ToSet(r))!.Value).ToList();

        Assert.Equal("HHLHNHHHNNH", string.Concat(referencePicks.Select(p => "HNL"[p])));
        Assert.Equal(8, LongestLowWait(readiness, referencePicks)); // above the 6 that 4:2:1 should allow
        Assert.Equal("HHLHNHHHLHN", string.Concat(schedulerPicks.Select(p => "HNL"[p])));
        Assert.True(LongestLowWait(readiness, schedulerPicks) <= 6);
    }

    [Fact]
    public void LaneScheduler_keeps_low_within_6_deliveries_under_100000_random_picks_of_emptying_and_refilling_lanes()
    {
        var random = new Random(162);
        var scheduler = new LaneScheduler(new LaneCycle(LaneWeights.Default));
        var readiness = new List<bool[]>();
        var picks = new List<int>();
        for (var i = 0; i < 100_000; i++)
        {
            bool[] ready = [random.Next(4) != 0, random.Next(3) != 0, random.Next(8) != 0];
            if (!ready.Any(r => r))
                ready[2] = true;
            readiness.Add(ready);
            picks.Add((int)scheduler.Next(ToSet(ready))!.Value);
        }

        Assert.True(LongestLowWait(readiness, picks) <= 6);
    }
}
