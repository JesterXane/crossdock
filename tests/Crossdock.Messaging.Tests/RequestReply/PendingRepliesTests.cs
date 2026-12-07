using Crossdock.Messaging.RequestReply;
using Microsoft.Extensions.Time.Testing;

namespace Crossdock.Messaging.Tests.RequestReply;

/// <summary>MSG 8: the table of callers waiting for replies, by correlation id, on a fake clock (1 tick = 1 minute).</summary>
public sealed class PendingRepliesTests
{
    private static readonly DateTimeOffset Tick0 = new(2026, 12, 7, 0, 0, 0, TimeSpan.Zero);
    private static readonly TimeSpan Keep = TimeSpan.FromMinutes(60);

    private static long TickMs(int tick) => (Tick0 + TimeSpan.FromMinutes(tick)).ToUnixTimeMilliseconds();

    [Fact]
    public async Task A_reply_reaches_the_caller_waiting_for_its_correlation_id()
    {
        var time = new FakeTimeProvider(Tick0);
        using var table = new PendingReplies<string>(time, Keep);
        var id = Guid.CreateVersion7();
        var wait = table.Register(id, TickMs(10));
        Assert.NotNull(wait);
        Assert.True(table.IsWaiting(id));

        time.Advance(TimeSpan.FromMinutes(3));
        Assert.Equal(ReplyMatch.Delivered, table.Complete(id, "pong"));

        var result = await wait;
        Assert.Equal(new ReplyWaitResult<string>(ReplyWaitEnd.Replied, "pong", TickMs(3)), result);
        Assert.False(table.IsWaiting(id));
        Assert.Equal(ReplyWaitEnd.Replied, table.EndOf(id));
        Assert.Equal(new ReplyCounts(1, 1, 0, 0, 0, 0, 0), table.Counts);
    }

    [Fact]
    public async Task With_no_reply_the_wait_times_out_exactly_at_its_deadline_and_not_before()
    {
        var time = new FakeTimeProvider(Tick0);
        using var table = new PendingReplies<string>(time, Keep);
        var id = Guid.CreateVersion7();
        var wait = table.Register(id, TickMs(5))!;

        time.Advance(TimeSpan.FromMinutes(5) - TimeSpan.FromMilliseconds(1));
        Assert.False(wait.IsCompleted);
        time.Advance(TimeSpan.FromMilliseconds(1));

        var result = await wait;
        Assert.Equal(ReplyWaitEnd.TimedOut, result.End);
        Assert.Equal(TickMs(5), result.EndedAtMs);
        Assert.Null(result.Reply);
        Assert.Equal(0, table.Waiting);
    }

    [Fact]
    public async Task A_reply_after_the_timeout_is_late_and_not_delivered()
    {
        var time = new FakeTimeProvider(Tick0);
        using var table = new PendingReplies<string>(time, Keep);
        var id = Guid.CreateVersion7();
        var wait = table.Register(id, TickMs(5))!;
        time.Advance(TimeSpan.FromMinutes(5));
        Assert.Equal(ReplyWaitEnd.TimedOut, (await wait).End);

        time.Advance(TimeSpan.FromMinutes(1));
        Assert.Equal(ReplyMatch.LateAfterTimeout, table.Complete(id, "too late"));
        Assert.Equal(ReplyWaitEnd.TimedOut, (await wait).End);
        Assert.Equal(new ReplyCounts(1, 0, 1, 0, 1, 0, 0), table.Counts);
    }

    [Fact]
    public async Task A_cancelled_wait_ends_at_once_and_a_later_reply_is_late_after_cancel()
    {
        var time = new FakeTimeProvider(Tick0);
        using var table = new PendingReplies<string>(time, Keep);
        var id = Guid.CreateVersion7();
        var wait = table.Register(id, TickMs(10))!;
        time.Advance(TimeSpan.FromMinutes(2));

        Assert.True(table.Cancel(id));
        Assert.False(table.Cancel(id));
        var result = await wait;
        Assert.Equal((ReplyWaitEnd.Cancelled, TickMs(2)), (result.End, result.EndedAtMs));

        Assert.Equal(ReplyMatch.LateAfterCancel, table.Complete(id, "late"));
        time.Advance(TimeSpan.FromMinutes(20));
        Assert.Equal(ReplyWaitEnd.Cancelled, (await wait).End); // the deadline passing changes nothing
        Assert.Equal(new ReplyCounts(1, 0, 0, 1, 1, 0, 0), table.Counts);
    }

    [Fact]
    public async Task A_second_reply_to_the_same_request_is_a_duplicate_and_not_delivered_twice()
    {
        var time = new FakeTimeProvider(Tick0);
        using var table = new PendingReplies<string>(time, Keep);
        var id = Guid.CreateVersion7();
        var wait = table.Register(id, TickMs(10))!;

        Assert.Equal(ReplyMatch.Delivered, table.Complete(id, "first"));
        Assert.Equal(ReplyMatch.Duplicate, table.Complete(id, "second"));
        Assert.Equal("first", (await wait).Reply);
        Assert.Equal(1, table.Counts.Duplicates);
    }

    [Fact]
    public void A_reply_nobody_waits_for_is_unmatched_and_an_ended_wait_is_forgotten_after_the_keep_time()
    {
        var time = new FakeTimeProvider(Tick0);
        using var table = new PendingReplies<string>(time, Keep);
        Assert.Equal(ReplyMatch.Unmatched, table.Complete(Guid.CreateVersion7(), "stray"));

        var id = Guid.CreateVersion7();
        table.Register(id, TickMs(5));
        time.Advance(TimeSpan.FromMinutes(5)); // timed out at tick 5, remembered until tick 65
        Assert.Equal(1, table.Remembered);
        time.Advance(TimeSpan.FromMinutes(59));
        Assert.Equal(ReplyWaitEnd.TimedOut, table.EndOf(id));
        time.Advance(TimeSpan.FromMinutes(1));
        Assert.Null(table.EndOf(id));
        Assert.Equal(0, table.Remembered);
        Assert.Equal(ReplyMatch.Unmatched, table.Complete(id, "very late"));
        Assert.Equal(2, table.Counts.Unmatched);
    }

    [Fact]
    public void A_correlation_id_cannot_be_registered_twice_while_it_waits_or_is_remembered()
    {
        var time = new FakeTimeProvider(Tick0);
        using var table = new PendingReplies<string>(time, Keep);
        var id = Guid.CreateVersion7();
        Assert.NotNull(table.Register(id, TickMs(5)));
        Assert.Null(table.Register(id, TickMs(5)));
        table.Complete(id, "x");
        Assert.Null(table.Register(id, TickMs(9)));
    }

    [Fact]
    public async Task A_deadline_already_reached_times_out_at_once()
    {
        var time = new FakeTimeProvider(Tick0 + TimeSpan.FromMinutes(10));
        using var table = new PendingReplies<string>(time, Keep);
        var wait = table.Register(Guid.CreateVersion7(), TickMs(10))!;
        Assert.True(wait.IsCompleted);
        Assert.Equal(ReplyWaitEnd.TimedOut, (await wait).End);
    }

    [Fact]
    public async Task Each_deadline_fires_on_its_own_tick_in_order()
    {
        var time = new FakeTimeProvider(Tick0);
        using var table = new PendingReplies<int>(time, Keep);
        var waits = Enumerable.Range(1, 5).Select(tick => table.Register(Guid.CreateVersion7(), TickMs(tick * 10))!).ToArray();

        for (var tick = 1; tick <= 5; tick++)
        {
            time.Advance(TimeSpan.FromMinutes(10));
            Assert.Equal(tick, waits.Count(w => w.IsCompleted));
        }

        foreach (var (wait, i) in waits.Select((w, i) => (w, i)))
            Assert.Equal(TickMs((i + 1) * 10), (await wait).EndedAtMs);
    }

    [Fact]
    public async Task A_thousand_concurrent_callers_each_get_their_own_reply()
    {
        var time = new FakeTimeProvider(Tick0);
        using var table = new PendingReplies<Guid>(time, Keep);
        var ids = Enumerable.Range(0, 1000).Select(_ => Guid.CreateVersion7()).ToArray();
        var waits = ids.Select(id => table.Register(id, TickMs(10))!).ToArray();

        // Replies arrive from many threads, in an order unrelated to the requests'.
        await Parallel.ForEachAsync(Enumerable.Reverse(ids), new ParallelOptions { MaxDegreeOfParallelism = 16 }, (id, _) =>
        {
            Assert.Equal(ReplyMatch.Delivered, table.Complete(id, id));
            return ValueTask.CompletedTask;
        });

        var results = await Task.WhenAll(waits);
        for (var i = 0; i < ids.Length; i++)
            Assert.Equal((ReplyWaitEnd.Replied, ids[i]), (results[i].End, results[i].Reply));
        Assert.Equal(new ReplyCounts(1000, 1000, 0, 0, 0, 0, 0), table.Counts);
        Assert.Equal(0, table.Waiting);
    }

    [Fact]
    public async Task Disposing_ends_every_wait_as_stopped()
    {
        var time = new FakeTimeProvider(Tick0);
        var table = new PendingReplies<string>(time, Keep);
        var wait = table.Register(Guid.CreateVersion7(), TickMs(10))!;
        table.Dispose();
        Assert.Equal(ReplyWaitEnd.Stopped, (await wait).End);
        Assert.Throws<ObjectDisposedException>(() => { _ = table.Register(Guid.CreateVersion7(), TickMs(10)); });
    }

    [Fact]
    public void Without_a_keep_time_an_ended_wait_is_not_remembered()
    {
        var time = new FakeTimeProvider(Tick0);
        using var table = new PendingReplies<string>(time, TimeSpan.Zero);
        var id = Guid.CreateVersion7();
        table.Register(id, TickMs(5));
        table.Complete(id, "x");
        Assert.Equal(ReplyMatch.Unmatched, table.Complete(id, "y"));
        Assert.Equal(0, table.Remembered);
    }

    [Fact]
    public async Task A_reply_at_the_deadline_is_late_even_when_the_timer_has_not_fired_yet()
    {
        // The real clock fires a timer a little after its due time; here the timer never fires, so only the deadline
        // check in Complete can tell the reply is late.
        var time = new StalledTimers(Tick0);
        using var table = new PendingReplies<string>(time, Keep);
        var onTime = Guid.CreateVersion7();
        var late = Guid.CreateVersion7();
        var onTimeWait = table.Register(onTime, TickMs(5))!;
        var lateWait = table.Register(late, TickMs(5))!;

        time.Now = Tick0 + TimeSpan.FromMinutes(5) - TimeSpan.FromMilliseconds(1);
        Assert.Equal(ReplyMatch.Delivered, table.Complete(onTime, "on time"));
        time.Now = Tick0 + TimeSpan.FromMinutes(5);
        Assert.Equal(ReplyMatch.LateAfterTimeout, table.Complete(late, "at the deadline"));

        Assert.Equal(ReplyWaitEnd.Replied, (await onTimeWait).End);
        Assert.Equal(new ReplyWaitResult<string>(ReplyWaitEnd.TimedOut, null, TickMs(5)), await lateWait);
        Assert.Equal(ReplyWaitEnd.TimedOut, table.EndOf(late));
        Assert.Equal(ReplyMatch.LateAfterTimeout, table.Complete(late, "again")); // remembered as timed out
        Assert.Equal(new ReplyCounts(2, 1, 1, 0, 2, 0, 0), table.Counts);
    }

    /// <summary>A clock set by hand whose timers never fire.</summary>
    private sealed class StalledTimers(DateTimeOffset start) : TimeProvider
    {
        public DateTimeOffset Now { get; set; } = start;

        public override DateTimeOffset GetUtcNow() => Now;

        public override ITimer CreateTimer(TimerCallback callback, object? state, TimeSpan dueTime, TimeSpan period) => new Never();

        private sealed class Never : ITimer
        {
            public bool Change(TimeSpan dueTime, TimeSpan period) => true;

            public void Dispose()
            {
            }

            public ValueTask DisposeAsync() => ValueTask.CompletedTask;
        }
    }
}
