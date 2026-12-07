using System.Threading.Channels;
using Crossdock.Infrastructure.ChangeLog;
using Crossdock.Messaging.Broker;
using Crossdock.Messaging.Data;
using Crossdock.Messaging.Data.Entities;
using Microsoft.EntityFrameworkCore;
using Microsoft.Extensions.DependencyInjection;
using Microsoft.Extensions.Logging;

namespace Crossdock.Messaging.Scheduling;

/// <summary>An audit row of a scheduled message, to write: who did it and when.</summary>
internal abstract record ScheduleAuditRow(Guid ScheduleId, string Actor, long AtMs)
{
    public abstract string Code { get; }
}

/// <summary>SCHEDULED: the target, the due time and where the message waits in the delay log.</summary>
internal sealed record ScheduledRow(Guid ScheduleId, string Actor, long AtMs, TargetKind Kind, Guid TargetId, long DueMs, Guid DelayPartitionId, long DelayOffset)
    : ScheduleAuditRow(ScheduleId, Actor, AtMs)
{
    public override string Code => ScheduleCodes.Scheduled;
}

/// <summary>RELEASED, with why its publish failed when it did.</summary>
internal sealed record ReleasedRow(Guid ScheduleId, string Actor, long AtMs, string? Failure) : ScheduleAuditRow(ScheduleId, Actor, AtMs)
{
    public override string Code => ScheduleCodes.Released;
}

/// <summary>CANCELLED.</summary>
internal sealed record CancelledRow(Guid ScheduleId, string Actor, long AtMs) : ScheduleAuditRow(ScheduleId, Actor, AtMs)
{
    public override string Code => ScheduleCodes.Cancelled;
}

/// <summary>
/// Writes the schedule audit (messaging_schedule_actions and its subtypes) off the hot path: rows are queued and written in
/// batches by one background writer, one save per actor (the change log records the actor of each save, rule 7). The delay
/// log is the commit point; a row is written after its record, and a row that exists already is skipped, so writing a row
/// twice (a crash, then startup reconciliation) adds nothing.
/// </summary>
internal sealed partial class ScheduleAudit : IAsyncDisposable
{
    private const int MaxBatch = 512;

    private readonly IServiceScopeFactory _scopes;
    private readonly ILogger<ScheduleAudit> _logger;
    private readonly Channel<(ScheduleAuditRow? Row, TaskCompletionSource? Done)> _queue =
        Channel.CreateUnbounded<(ScheduleAuditRow?, TaskCompletionSource?)>(new UnboundedChannelOptions { SingleReader = true });

    private readonly Task _writer;

    public ScheduleAudit(IServiceScopeFactory scopes, ILogger<ScheduleAudit> logger)
    {
        _scopes = scopes;
        _logger = logger;
        _writer = Task.Run(RunAsync);
    }

    /// <summary>How many rows the writer has written.</summary>
    public long Written => Interlocked.Read(ref _written);

    private long _written;

    /// <summary>Queues a row; it is written soon, in a batch.</summary>
    public void Enqueue(ScheduleAuditRow row) => _queue.Writer.TryWrite((row, null));

    /// <summary>Queues a row and waits until it is written.</summary>
    public Task WriteAsync(ScheduleAuditRow row)
    {
        var done = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        if (!_queue.Writer.TryWrite((row, done)))
            throw new ObjectDisposedException(nameof(ScheduleAudit));
        return done.Task;
    }

    /// <summary>Waits until every row queued before the call is written.</summary>
    public Task FlushAsync()
    {
        var done = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        return _queue.Writer.TryWrite((null, done)) ? done.Task : Task.CompletedTask;
    }

    /// <summary>Writes the rows now, skipping those that exist (startup reconciliation).</summary>
    public async Task<int> WriteNowAsync(IReadOnlyList<ScheduleAuditRow> rows, CancellationToken cancellationToken = default)
    {
        var written = 0;
        foreach (var chunk in rows.Chunk(MaxBatch))
            written += await SaveAsync(chunk, cancellationToken);
        return written;
    }

    private async Task RunAsync()
    {
        var batch = new List<(ScheduleAuditRow? Row, TaskCompletionSource? Done)>(MaxBatch);
        while (await _queue.Reader.WaitToReadAsync())
        {
            batch.Clear();
            while (batch.Count < MaxBatch && _queue.Reader.TryRead(out var item))
                batch.Add(item);
            try
            {
                var rows = batch.Where(b => b.Row is not null).Select(b => b.Row!).ToList();
                if (rows.Count > 0)
                    await SaveAsync(rows, CancellationToken.None);
                foreach (var (_, done) in batch)
                    done?.TrySetResult();
            }
            catch (Exception e) when (e is DbUpdateException or InvalidOperationException or ObjectDisposedException)
            {
                // The log holds every fact; startup reconciliation writes what this batch could not.
                LogWriteFailed(_logger, e, batch.Count);
                foreach (var (_, done) in batch)
                    done?.TrySetException(e);
            }
        }
    }

    private async Task<int> SaveAsync(IReadOnlyList<ScheduleAuditRow> rows, CancellationToken cancellationToken)
    {
        var written = 0;
        foreach (var byActor in rows.GroupBy(r => r.Actor, StringComparer.Ordinal))
        {
            await using var scope = _scopes.CreateAsyncScope();
            scope.ServiceProvider.GetRequiredService<ActorContext>().Set(byActor.Key);
            var db = scope.ServiceProvider.GetRequiredService<MessagingDbContext>();
            var ids = byActor.Select(r => r.ScheduleId).Distinct().ToList();
            var existing = (await db.ScheduleActions.AsNoTracking()
                    .Where(a => ids.Contains(a.ScheduleId))
                    .Select(a => new { a.ScheduleId, a.ActionCode })
                    .ToListAsync(cancellationToken))
                .Select(a => (a.ScheduleId, a.ActionCode))
                .ToHashSet();
            foreach (var row in byActor)
            {
                if (!existing.Add((row.ScheduleId, row.Code)))
                    continue;
                var action = new ScheduleAction
                {
                    Id = BrokerIds.New(DateTimeOffset.FromUnixTimeMilliseconds(row.AtMs)),
                    ScheduleId = row.ScheduleId,
                    ActionCode = row.Code,
                    Actor = row.Actor,
                    At = DateTimeOffset.FromUnixTimeMilliseconds(row.AtMs).UtcDateTime,
                };
                db.ScheduleActions.Add(action);
                switch (row)
                {
                    case ScheduledRow s:
                        db.ScheduledMessages.Add(new ScheduledMessage
                        {
                            ActionId = action.Id,
                            TargetKindCode = DelayFormat.Code(s.Kind),
                            TargetId = s.TargetId,
                            DueAt = DateTimeOffset.FromUnixTimeMilliseconds(s.DueMs).UtcDateTime,
                            DelayPartitionId = s.DelayPartitionId,
                            DelayOffset = s.DelayOffset,
                        });
                        break;
                    case ReleasedRow { Failure: { } failure }:
                        db.ScheduleReleaseFailures.Add(new ScheduleReleaseFailure { ActionId = action.Id, Reason = Truncate(failure) });
                        break;
                }

                written++;
            }

            await db.SaveChangesAsync(cancellationToken);
        }

        Interlocked.Add(ref _written, written);
        return written;
    }

    private static string Truncate(string text) => text.Length <= 1024 ? text : text[..1024];

    public async ValueTask DisposeAsync()
    {
        _queue.Writer.TryComplete();
        await _writer;
    }

    [LoggerMessage(Level = LogLevel.Warning, Message = "Writing {Count} schedule audit rows failed; startup reconciliation writes them from the delay log.")]
    private static partial void LogWriteFailed(ILogger logger, Exception exception, int count);
}
