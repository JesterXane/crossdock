using System.Text;
using Crossdock.Contracts;
using Crossdock.Messaging.Data.Entities;
using Crossdock.Messaging.Scheduling;
using Crossdock.Messaging.Storage;
using Microsoft.EntityFrameworkCore;
using Microsoft.Extensions.Time.Testing;

namespace Crossdock.Messaging.Tests.Scheduling;

/// <summary>Shared helpers for the MSG 7 tests. One tick of the simulation clock is one minute.</summary>
internal static class SchedulingTestKit
{
    /// <summary>The operator in the scheduling tests (a test actor, not a real person).</summary>
    public const string Operator = "ops:test-scheduler";

    public static readonly DateTimeOffset Start = new(2026, 12, 7, 0, 0, 0, TimeSpan.Zero);

    public static readonly TimeSpan Tick = TimeSpan.FromMinutes(1);

    /// <summary>The time of tick <paramref name="tick"/>.</summary>
    public static DateTimeOffset AtTick(int tick) => Start + (Tick * tick);

    /// <summary>The tick the clock is at.</summary>
    public static int TickOf(this FakeTimeProvider time) => (int)((time.GetUtcNow() - Start) / Tick);

    public static MessageScheduler Scheduler(this MessagingTestHost host) => host.Get<MessageScheduler>();

    /// <summary>Waits until every message due now is released (the release runs on its own, woken by the timer).</summary>
    public static Task SettleAsync(this MessagingTestHost host) => host.Scheduler().WhenIdleAsync().WaitAsync(TimeSpan.FromSeconds(30));

    /// <summary>Moves the clock on by one tick and waits for the releases it made due.</summary>
    public static async Task AdvanceTickAsync(this MessagingTestHost host, FakeTimeProvider time)
    {
        time.Advance(Tick);
        await host.SettleAsync();
    }

    public static async Task<Result<T, SchedulingError>> ScheduleCommandAsync<T>(
        this MessagingTestHost host, Func<SchedulingCommands, Task<Result<T, SchedulingError>>> action, string actor = Operator)
        where T : notnull
    {
        await using var scope = host.Scope(actor);
        return await action(scope.Get<SchedulingCommands>());
    }

    public static async Task<T> ScheduleOkAsync<T>(
        this MessagingTestHost host, Func<SchedulingCommands, Task<Result<T, SchedulingError>>> action, string actor = Operator)
        where T : notnull
    {
        var result = await host.ScheduleCommandAsync(action, actor);
        Assert.True(result.IsSuccess, result.IsFailure ? $"{result.Error.Code}: {result.Error.Message}" : null);
        return result.Value;
    }

    public static Task<Scheduled> ScheduleAsync(
        this MessagingTestHost host, ScheduleTarget target, AppendRecord message, DeliveryTime when, TimeSpan? ttl = null, Crossdock.Messaging.Groups.Priority.PriorityLane? lane = null,
        string actor = Operator) =>
        host.ScheduleOkAsync(c => c.HandleAsync(new ScheduleMessage(target, message, when, ttl, lane)), actor);

    public static Task<Result<ScheduleInfo, SchedulingError>> CancelAsync(this MessagingTestHost host, Guid id, string actor = Operator) =>
        host.ScheduleCommandAsync(c => c.HandleAsync(new CancelScheduled(id)), actor);

    public static Task<ScheduleInfo> InspectAsync(this MessagingTestHost host, Guid id) =>
        host.ScheduleOkAsync(c => c.HandleAsync(new InspectScheduled(id)));

    public static Task<IReadOnlyList<ScheduleInfo>> ListAsync(this MessagingTestHost host, int limit = 1000) =>
        host.ScheduleOkAsync(c => c.HandleAsync(new ListScheduled(limit)));

    public static AppendRecord Text(string value, string? key = null) =>
        new(key is null ? null : Encoding.UTF8.GetBytes(key), Encoding.UTF8.GetBytes(value));

    /// <summary>The schedule audit, oldest first, with the subtypes.</summary>
    public static async Task<List<(ScheduleAction Action, ScheduledMessage? Detail, ScheduleReleaseFailure? Failure)>> ScheduleAuditAsync(this MessagingTestHost host)
    {
        await host.Scheduler().FlushAuditAsync();
        await using var scope = host.Scope();
        var db = scope.Db();
        var actions = await db.ScheduleActions.AsNoTracking().ToListAsync();
        var details = await db.ScheduledMessages.AsNoTracking().ToDictionaryAsync(d => d.ActionId);
        var failures = await db.ScheduleReleaseFailures.AsNoTracking().ToDictionaryAsync(f => f.ActionId);
        return [.. actions.OrderBy(a => a.Id).Select(a => (a, details.GetValueOrDefault(a.Id), failures.GetValueOrDefault(a.Id)))];
    }

    /// <summary>Every record of a topic, partition by partition, in offset order.</summary>
    public static List<LogRecord> Records(this Crossdock.Messaging.Broker.TopicLog topic) =>
        [.. topic.Layout.Partitions.SelectMany(p => topic.Handle(p.Id)?.Log is { } log ? ReadAll(log) : [])];

    private static IEnumerable<LogRecord> ReadAll(PartitionLog log)
    {
        var offset = log.LogStartOffset;
        while (offset < log.LogEndOffset)
        {
            var read = log.Read(offset, 1 << 20).Value;
            foreach (var record in read.Records.Where(r => r.Offset >= offset && !r.IsReserved))
                yield return record;
            if (read.NextOffset <= offset)
                yield break;
            offset = read.NextOffset;
        }
    }

    public static string Value(this LogRecord record) => record.Value is null ? "<null>" : Encoding.UTF8.GetString(record.Value);
}
