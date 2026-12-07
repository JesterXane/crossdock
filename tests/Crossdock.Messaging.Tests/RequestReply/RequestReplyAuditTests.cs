using System.Threading.Channels;
using Crossdock.Infrastructure.Normalization;
using Crossdock.Messaging.Data;
using Crossdock.Messaging.Data.Entities;
using Crossdock.Messaging.RequestReply;
using Crossdock.Messaging.Tests.Groups;
using Microsoft.EntityFrameworkCore;
using Microsoft.EntityFrameworkCore.Diagnostics;
using Microsoft.Extensions.DependencyInjection;
using Microsoft.Extensions.Hosting;
using Microsoft.Extensions.Logging;
using Microsoft.Extensions.Time.Testing;
using static Crossdock.Messaging.Tests.RequestReply.RequestReplyTestKit;

namespace Crossdock.Messaging.Tests.RequestReply;

/// <summary>
/// The MSG 8 audit writer: a late reply that was never stored has a natural key, so recording it again adds nothing (rule 4);
/// its copied columns are checked in C# (rule 6); a failed batch is retried with backoff and never dropped; at shutdown it
/// retries until the host's shutdown timeout, then logs every unwritten row in full.
/// </summary>
public sealed class RequestReplyAuditTests
{
    private static readonly Guid Correlation = Guid.Parse("01938c2e-1111-7222-8333-444455556666");
    private static readonly Guid GoneInbox = Guid.Parse("01938c2e-aaaa-7bbb-8ccc-ddddeeeeffff");

    private static LateReplyRow Unstored(string repliedBy, Guid? correlation = null) =>
        new(correlation ?? Correlation, RequestCodes.InboxExpired, Start.ToUnixTimeMilliseconds(), GoneInbox, repliedBy, null);

    [Fact]
    public async Task A_reply_to_a_gone_inbox_recorded_twice_by_the_same_responder_is_one_row()
    {
        var time = new FakeTimeProvider(Start);
        await using var host = await StartAsync(time);
        var rpc = host.Rpc();

        Assert.Equal(ReplyDelivery.InboxGone, await rpc.ReplyAsync(GoneInbox, Correlation, ReplyStatus.Ok, [1], "svc:a"));
        Assert.Equal(ReplyDelivery.InboxGone, await rpc.ReplyAsync(GoneInbox, Correlation, ReplyStatus.Ok, [1], "svc:a")); // a retried responder
        await rpc.Audit.FlushAsync().WaitAsync(TimeSpan.FromSeconds(30));
        Assert.Equal(0, await rpc.Audit.WriteNowAsync([Unstored("svc:a"), Unstored("svc:a")]).WaitAsync(TimeSpan.FromSeconds(30))); // again, and twice in one batch
        Assert.Equal(1, await rpc.Audit.WriteNowAsync([Unstored("svc:b")])); // another responder is another fact

        var late = await host.LateRepliesAsync(); // also checks each responder is stored once, in the unstored subtype only
        Assert.Equal([("svc:a", (LateReplyPosition?)null), ("svc:b", null)], late.Select(l => (l.RepliedBy, l.Position)).Order());
        await using var scope = host.Scope();
        Assert.Empty(await scope.Db().LateReplyResponders.ToListAsync());
        Assert.Equal(2, await scope.Db().UnstoredLateReplies.CountAsync());
    }

    [Fact]
    public async Task A_save_whose_copied_correlation_id_or_reason_differs_from_its_late_reply_is_refused()
    {
        var time = new FakeTimeProvider(Start);
        await using var host = await StartAsync(time);
        var id = Guid.Parse("01938c2e-0000-7000-8000-000000000001");

        await using (var scope = host.Scope(RequestReplyAudit.Actor))
        {
            var db = scope.Db();
            db.LateReplies.Add(new LateReply { Id = id, CorrelationId = Correlation, ReasonCode = RequestCodes.InboxExpired, Actor = RequestReplyAudit.Actor, At = Start.UtcDateTime, InboxId = GoneInbox });
            db.UnstoredLateReplies.Add(new UnstoredLateReply { LateReplyId = id, CorrelationId = Correlation, ReasonCode = RequestCodes.TimedOut, RepliedBy = "svc:a" });
            var refused = await Assert.ThrowsAsync<InvalidOperationException>(() => db.SaveChangesAsync());
            Assert.Contains("copies", refused.Message, StringComparison.Ordinal);
            Assert.Throws<InvalidOperationException>(() => db.SaveChanges()); // the synchronous save checks too
        }

        await using (var scope = host.Scope(RequestReplyAudit.Actor))
        {
            var db = scope.Db();
            Assert.Empty(await db.LateReplies.ToListAsync()); // nothing was saved
            db.LateReplies.Add(new LateReply { Id = id, CorrelationId = Correlation, ReasonCode = RequestCodes.InboxExpired, Actor = RequestReplyAudit.Actor, At = Start.UtcDateTime, InboxId = GoneInbox });
            db.UnstoredLateReplies.Add(new UnstoredLateReply { LateReplyId = id, CorrelationId = Correlation, ReasonCode = RequestCodes.InboxExpired, RepliedBy = "svc:a" });
            await db.SaveChangesAsync(); // equal copies save
        }

        await using (var scope = host.Scope(RequestReplyAudit.Actor))
        {
            var db = scope.Db();
            var row = await db.LateReplies.SingleAsync();
            row.ReasonCode = RequestCodes.Unmatched; // changing the source without its copy is refused too
            await Assert.ThrowsAsync<InvalidOperationException>(() => db.SaveChangesAsync());
        }
    }

    [Fact]
    public async Task The_copied_columns_of_an_unstored_late_reply_carry_their_written_reason_and_RepliedBy_is_not_copied()
    {
        await using var host = await StartAsync(new FakeTimeProvider(Start));
        await using var scope = host.Scope();
        var entity = scope.Db().Model.FindEntityType(typeof(UnstoredLateReply))!;
        Assert.Contains("messaging_late_replies.CorrelationId", entity.FindProperty(nameof(UnstoredLateReply.CorrelationId))!.GetCopyReason(), StringComparison.Ordinal);
        Assert.Contains("messaging_late_replies.ReasonCode", entity.FindProperty(nameof(UnstoredLateReply.ReasonCode))!.GetCopyReason(), StringComparison.Ordinal);
        Assert.Null(entity.FindProperty(nameof(UnstoredLateReply.RepliedBy))!.GetCopyReason());
        Assert.Contains(entity.GetIndexes(), i => i.IsUnique && i.Properties.Select(p => p.Name).SequenceEqual(["CorrelationId", "ReasonCode", "RepliedBy"]));
    }

    [Fact]
    public async Task A_failed_batch_is_retried_after_100_ms_doubling_to_30_s_on_the_app_clock_and_written_once()
    {
        const int failures = 10;
        var time = new TimerRecordingTime(new FakeTimeProvider(Start));
        var db = new FailLateReplySaves(failures);
        await using var host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions
        {
            Time = time, Jitter = FixedJitter.Full, BackgroundServices = false, ExtraInterceptors = [db],
        });
        var audit = host.Rpc().Audit;
        while (time.Timers.Reader.TryRead(out _))
        {
            // timers the host created at startup are not the writer's
        }

        audit.Enqueue(Unstored("svc:a"));
        double[] expected = [100, 200, 400, 800, 1_600, 3_200, 6_400, 12_800, 25_600, 30_000];
        for (var attempt = 1; attempt <= failures; attempt++)
        {
            Assert.Equal(attempt, await db.Attempts.Reader.ReadAsync().AsTask().WaitAsync(TimeSpan.FromSeconds(30)));
            var due = await time.Timers.Reader.ReadAsync().AsTask().WaitAsync(TimeSpan.FromSeconds(30));
            Assert.Equal(expected[attempt - 1], due.TotalMilliseconds);
            time.Inner.Advance(due - TimeSpan.FromMilliseconds(1));
            Assert.False(db.Attempts.Reader.TryPeek(out _)); // not retried before its wait is over
            time.Inner.Advance(TimeSpan.FromMilliseconds(1));
        }

        Assert.Equal(failures + 1, await db.Attempts.Reader.ReadAsync().AsTask().WaitAsync(TimeSpan.FromSeconds(30)));
        await audit.FlushAsync().WaitAsync(TimeSpan.FromSeconds(30));
        Assert.Equal(failures, audit.FailedAttempts);
        Assert.Single(await host.LateRepliesAsync()); // written once, nothing dropped
    }

    [Fact]
    public async Task At_shutdown_a_failing_writer_retries_until_the_shutdown_timeout_then_logs_every_unwritten_row_in_full()
    {
        var logs = new CapturingLoggerProvider();
        var db = new FailLateReplySaves(int.MaxValue);
        var timeout = TimeSpan.FromMilliseconds(800);
        var host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions
        {
            BackgroundServices = false, ExtraInterceptors = [db], Logger = logs,
            Services = s => s.Configure<HostOptions>(o => o.ShutdownTimeout = timeout),
        });
        try
        {
            var audit = host.Rpc().Audit;
            LateReplyRow[] rows = [Unstored("svc:a"), Unstored("svc:b", Guid.Parse("01938c2e-2222-7222-8333-444455556666"))];
            foreach (var row in rows)
                audit.Enqueue(row);
            await db.Attempts.Reader.ReadAsync().AsTask().WaitAsync(TimeSpan.FromSeconds(30));

            var stopping = System.Diagnostics.Stopwatch.StartNew();
            await host.StopAsync().WaitAsync(TimeSpan.FromSeconds(60)); // never hangs
            stopping.Stop();

            Assert.True(stopping.Elapsed >= timeout - TimeSpan.FromMilliseconds(50), $"stopped after {stopping.Elapsed}");
            Assert.True(audit.FailedAttempts >= 3, $"{audit.FailedAttempts} attempts"); // 0, 100 and 300 ms, at least, before 800 ms
            Assert.Equal(2, audit.Unwritten);
            var errors = logs.Entries.Where(e => e.Level == LogLevel.Error && e.Category == typeof(RequestReplyAudit).FullName).Select(e => e.Message).ToList();
            foreach (var row in rows)
                Assert.Contains("Request/reply audit row not written: " + row, errors); // the whole row, every field

            audit.Enqueue(Unstored("svc:c")); // after the writer stopped: logged, not lost silently
            Assert.Equal(3, audit.Unwritten);
        }
        finally
        {
            await host.DisposeAsync();
        }
    }

    /// <summary>Fails the first <c>failures</c> saves that add a late reply; posts each such attempt's number.</summary>
    private sealed class FailLateReplySaves(int failures) : SaveChangesInterceptor
    {
        private int _attempts;

        public Channel<int> Attempts { get; } = Channel.CreateUnbounded<int>();

        public override ValueTask<InterceptionResult<int>> SavingChangesAsync(DbContextEventData eventData, InterceptionResult<int> result, CancellationToken cancellationToken = default)
        {
            if (eventData.Context!.ChangeTracker.Entries<LateReply>().Any(e => e.State == EntityState.Added))
            {
                var attempt = Interlocked.Increment(ref _attempts);
                Attempts.Writer.TryWrite(attempt);
                if (attempt <= failures)
                    throw new DbUpdateException($"Simulated failure {attempt} writing the audit.");
            }

            return base.SavingChangesAsync(eventData, result, cancellationToken);
        }
    }

    /// <summary>A fake clock that posts the due time of every one-shot timer created on it (Task.Delay creates one).</summary>
    private sealed class TimerRecordingTime(FakeTimeProvider inner) : TimeProvider
    {
        public FakeTimeProvider Inner => inner;

        public Channel<TimeSpan> Timers { get; } = Channel.CreateUnbounded<TimeSpan>();

        public override DateTimeOffset GetUtcNow() => inner.GetUtcNow();

        public override long GetTimestamp() => inner.GetTimestamp();

        public override long TimestampFrequency => inner.TimestampFrequency;

        public override TimeZoneInfo LocalTimeZone => inner.LocalTimeZone;

        public override ITimer CreateTimer(TimerCallback callback, object? state, TimeSpan dueTime, TimeSpan period)
        {
            if (period == Timeout.InfiniteTimeSpan && dueTime != Timeout.InfiniteTimeSpan)
                Timers.Writer.TryWrite(dueTime);
            return inner.CreateTimer(callback, state, dueTime, period);
        }
    }
}
