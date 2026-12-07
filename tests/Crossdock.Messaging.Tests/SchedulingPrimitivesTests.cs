using Crossdock.Messaging.Scheduling;
using Microsoft.Extensions.Time.Testing;

namespace Crossdock.Messaging.Tests;

/// <summary>MSG 7: the time index of scheduled messages, the due-time timer and the TTL rules, on a fake clock (1 tick = 1 minute).</summary>
public sealed class SchedulingPrimitivesTests
{
    private static readonly DateTimeOffset Tick0 = new(2026, 12, 7, 0, 0, 0, TimeSpan.Zero);

    private static long TickMs(int tick) => (Tick0 + TimeSpan.FromMinutes(tick)).ToUnixTimeMilliseconds();

    [Fact]
    public void The_index_gives_due_entries_earliest_first_and_same_tick_entries_in_the_order_added()
    {
        var index = new DueIndex<string>();
        var ids = Enumerable.Range(0, 5).Select(_ => Guid.CreateVersion7()).ToArray();
        index.Add(ids[0], TickMs(100), "a");
        index.Add(ids[1], TickMs(50), "b");
        index.Add(ids[2], TickMs(100), "c");
        index.Add(ids[3], TickMs(100), "d");
        index.Add(ids[4], TickMs(101), "e");

        Assert.Equal(TickMs(50), index.EarliestDueMs);
        Assert.Empty(index.Due(TickMs(49)));
        Assert.Equal(["b"], index.Due(TickMs(99)).Select(d => d.Value));
        Assert.Equal(["b", "a", "c", "d"], index.Due(TickMs(100)).Select(d => d.Value));
        Assert.Equal(["b", "a"], index.Due(TickMs(100), max: 2).Select(d => d.Value));
        Assert.Equal(["b", "a", "c", "d", "e"], index.Pending().Select(p => p.Value));
    }

    [Fact]
    public void Removing_an_entry_takes_it_out_of_every_view_and_adding_an_id_twice_adds_it_once()
    {
        var index = new DueIndex<string>();
        var id = Guid.CreateVersion7();
        Assert.True(index.Add(id, TickMs(100), "a"));
        Assert.False(index.Add(id, TickMs(100), "a"));
        Assert.True(index.TryGet(id, out var due, out var value));
        Assert.Equal((TickMs(100), "a"), (due, value));

        Assert.True(index.Remove(id));
        Assert.False(index.Remove(id));
        Assert.False(index.Contains(id));
        Assert.Equal(0, index.Count);
        Assert.Null(index.EarliestDueMs);
        Assert.Empty(index.Due(long.MaxValue));
    }

    [Fact]
    public void The_timer_fires_exactly_at_the_due_tick_and_not_before()
    {
        var time = new FakeTimeProvider(Tick0);
        var fired = new List<long>();
        using var timer = new DueTimer(time, () => fired.Add(time.GetUtcNow().ToUnixTimeMilliseconds()));
        timer.ArmAt(TickMs(100));

        time.Advance(TimeSpan.FromMinutes(99));
        Assert.Empty(fired);
        time.Advance(TimeSpan.FromMinutes(1));
        Assert.Equal([TickMs(100)], fired);
        Assert.Null(timer.ArmedMs);
    }

    [Fact]
    public void Only_an_earlier_due_time_moves_the_timer()
    {
        var time = new FakeTimeProvider(Tick0);
        var fired = new List<long>();
        using var timer = new DueTimer(time, () => fired.Add(time.GetUtcNow().ToUnixTimeMilliseconds()));
        timer.ArmAt(TickMs(100));
        timer.ArmAt(TickMs(120)); // later: ignored, the owner arms it again when 100 fires
        Assert.Equal(TickMs(100), timer.ArmedMs);
        timer.ArmAt(TickMs(30));
        Assert.Equal(TickMs(30), timer.ArmedMs);

        time.Advance(TimeSpan.FromMinutes(30));
        Assert.Equal([TickMs(30)], fired);
        time.Advance(TimeSpan.FromMinutes(70));
        Assert.Single(fired); // disarmed when it fired; nothing armed it again
    }

    [Fact]
    public void A_due_time_already_past_fires_as_soon_as_the_clock_is_looked_at()
    {
        var time = new FakeTimeProvider(Tick0 + TimeSpan.FromMinutes(200));
        var fired = 0;
        using var timer = new DueTimer(time, () => fired++);
        timer.ArmAt(TickMs(100));
        time.Advance(TimeSpan.Zero);
        Assert.Equal(1, fired);
    }

    [Fact]
    public void A_disarmed_or_disposed_timer_does_not_fire()
    {
        var time = new FakeTimeProvider(Tick0);
        var fired = 0;
        var timer = new DueTimer(time, () => fired++);
        timer.ArmAt(TickMs(10));
        timer.Disarm();
        time.Advance(TimeSpan.FromMinutes(10));
        timer.ArmAt(TickMs(20));
        timer.Dispose();
        time.Advance(TimeSpan.FromMinutes(10));
        Assert.Equal(0, fired);
    }

    [Theory]
    [InlineData(null, null, null)]
    [InlineData(60_000L, null, 60_000L)]
    [InlineData(null, 30_000L, 30_000L)]
    [InlineData(60_000L, 30_000L, 30_000L)]
    [InlineData(10_000L, 30_000L, 10_000L)]
    public void When_the_message_and_its_queue_or_topic_both_set_a_ttl_the_shorter_wins(long? message, long? setting, long? expected) =>
        Assert.Equal(expected, TimeToLive.Effective(message, setting));

    [Fact]
    public void The_expiry_is_the_broker_append_time_plus_the_ttl_and_expires_at_that_instant()
    {
        var appended = TickMs(100);
        var expires = TimeToLive.ExpiresAt(appended, TimeSpan.FromMinutes(5).Ticks / TimeSpan.TicksPerMillisecond, null);
        Assert.Equal(TickMs(105), expires);
        Assert.False(TimeToLive.IsExpired(expires, TickMs(104)));
        Assert.True(TimeToLive.IsExpired(expires, TickMs(105)));
        Assert.False(TimeToLive.IsExpired(null, long.MaxValue));
        Assert.Equal(long.MaxValue, TimeToLive.ExpiresAt(appended, long.MaxValue, null));
        Assert.Null(TimeToLive.Validate(1));
        Assert.NotNull(TimeToLive.Validate(0));
    }
}
