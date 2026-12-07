using System.Threading.Channels;
using Crossdock.Infrastructure.ChangeLog;
using Crossdock.Messaging.Broker;
using Crossdock.Messaging.Data;
using Crossdock.Messaging.Data.Entities;
using Crossdock.Messaging.Scheduling;
using Microsoft.EntityFrameworkCore;
using Microsoft.Extensions.DependencyInjection;
using Microsoft.Extensions.Logging;

namespace Crossdock.Messaging.RequestReply;

/// <summary>An audit row of MSG 8, to write: who and when.</summary>
internal abstract record RequestAuditRow(Guid CorrelationId, string Actor, long AtMs);

/// <summary>A request that timed out or was cancelled (messaging_request_ends).</summary>
internal sealed record RequestEndRow(
    Guid CorrelationId, string EndCode, string Actor, long AtMs, Guid InboxId, TargetKind TargetKind, Guid TargetId, long TimeoutMs)
    : RequestAuditRow(CorrelationId, Actor, AtMs);

/// <summary>A reply that reached no caller (messaging_late_replies and its subtypes).</summary>
internal sealed record LateReplyRow(
    Guid CorrelationId, string ReasonCode, long AtMs, Guid InboxId, string? RepliedBy, (Guid PartitionId, long Offset)? Position)
    : RequestAuditRow(CorrelationId, RequestReplyAudit.Actor, AtMs);

/// <summary>A cancelled request a group skipped (messaging_cancelled_request_skips).</summary>
internal sealed record CancelledSkipRow(Guid CorrelationId, Guid GroupId, Guid PartitionId, long Offset, long AtMs)
    : RequestAuditRow(CorrelationId, RequestReplyAudit.Actor, AtMs);

/// <summary>
/// Writes the MSG 8 audit off the hot path: rows are queued and written in batches by one background writer, one save per
/// actor (the change log records the actor of each save, rule 7). Every row has a natural key, and a row whose key exists
/// already is skipped, so writing it twice adds nothing (rule 4): the correlation id of a request end, the inbox position of a
/// stored late reply, (correlation id, reason, responder) of a late reply that was never stored, and the group position of a
/// skip.
/// </summary>
/// <remarks>
/// A batch that fails is retried, never dropped: after 100 ms, then twice as long each time up to 30 s, on the app's clock.
/// At shutdown (<see cref="StopAsync"/>) the writer keeps retrying until the host's shutdown timeout runs out; then it logs
/// every row it could not write, in full, as an error, and stops, so shutdown never hangs.
/// </remarks>
internal sealed partial class RequestReplyAudit : IAsyncDisposable
{
    /// <summary>The actor of the broker's own rows: late replies and skips.</summary>
    public const string Actor = "system";

    private const int MaxBatch = 512;

    /// <summary>The first wait before a failed batch is retried; each later wait is twice as long, up to <see cref="MaxRetryDelay"/>.</summary>
    public static readonly TimeSpan FirstRetryDelay = TimeSpan.FromMilliseconds(100);

    public static readonly TimeSpan MaxRetryDelay = TimeSpan.FromSeconds(30);

    private readonly IServiceScopeFactory _scopes;
    private readonly TimeProvider _time;
    private readonly CancellationTokenSource _abandon = new();
    private readonly ILogger<RequestReplyAudit> _logger;
    private readonly Channel<(RequestAuditRow? Row, TaskCompletionSource? Done)> _queue =
        Channel.CreateUnbounded<(RequestAuditRow?, TaskCompletionSource?)>(new UnboundedChannelOptions { SingleReader = true });

    private readonly Task _writer;
    private long _written;
    private long _failedAttempts;
    private long _unwritten;

    public RequestReplyAudit(IServiceScopeFactory scopes, TimeProvider time, ILogger<RequestReplyAudit> logger)
    {
        _scopes = scopes;
        _time = time;
        _logger = logger;
        _writer = Task.Run(RunAsync);
    }

    /// <summary>How many rows have been written since startup.</summary>
    public long Written => Interlocked.Read(ref _written);

    /// <summary>How many batch writes failed (and were retried, or given up at shutdown) since startup.</summary>
    public long FailedAttempts => Interlocked.Read(ref _failedAttempts);

    /// <summary>How many rows were given up at shutdown (each logged in full as an error).</summary>
    public long Unwritten => Interlocked.Read(ref _unwritten);

    /// <summary>Queues a row; it is written soon, in a batch. After the writer stopped, the row is logged in full as an error.</summary>
    public void Enqueue(RequestAuditRow row)
    {
        if (!_queue.Writer.TryWrite((row, null)))
            GiveUp(row);
    }

    /// <summary>Queues a row and waits until it is written.</summary>
    public Task WriteAsync(RequestAuditRow row)
    {
        var done = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        if (!_queue.Writer.TryWrite((row, done)))
            throw new ObjectDisposedException(nameof(RequestReplyAudit));
        return done.Task;
    }

    /// <summary>Waits until every row queued before the call is written.</summary>
    public Task FlushAsync()
    {
        var done = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        return _queue.Writer.TryWrite((null, done)) ? done.Task : Task.CompletedTask;
    }

    /// <summary>Writes rows now, skipping those that exist (startup reconciliation).</summary>
    public async Task<int> WriteNowAsync(IReadOnlyList<RequestAuditRow> rows, CancellationToken cancellationToken = default)
    {
        var written = 0;
        foreach (var chunk in rows.Chunk(MaxBatch))
            written += await SaveAsync(chunk, cancellationToken);
        return written;
    }

    /// <summary>
    /// Stops the writer at shutdown: no row is queued any more, and the call returns once every queued row is written. While
    /// the database fails, the writer retries until <paramref name="cancellationToken"/> (the host's shutdown timeout) fires;
    /// then every unwritten row is logged in full as an error.
    /// </summary>
    public async Task StopAsync(CancellationToken cancellationToken)
    {
        _queue.Writer.TryComplete();
        await using (cancellationToken.Register(() => _abandon.Cancel()))
            await _writer;
    }

    private async Task RunAsync()
    {
        var batch = new List<(RequestAuditRow? Row, TaskCompletionSource? Done)>(MaxBatch);
        while (await _queue.Reader.WaitToReadAsync())
        {
            batch.Clear();
            while (batch.Count < MaxBatch && _queue.Reader.TryRead(out var item))
                batch.Add(item);
            var rows = batch.Where(b => b.Row is not null).Select(b => b.Row!).ToList();
            var delay = FirstRetryDelay;
            Exception? gaveUp = null;
            while (rows.Count > 0)
            {
                try
                {
                    await SaveAsync(rows, _abandon.Token);
                    break;
                }
                catch (Exception e) when (e is not OutOfMemoryException)
                {
                    // Any failure (a locked or lost database, a full disk) is retried: an audit row is never dropped while the app runs.
                    Interlocked.Increment(ref _failedAttempts);
                    if (_abandon.IsCancellationRequested)
                    {
                        gaveUp = e;
                        LogGaveUp(_logger, e, rows.Count);
                        foreach (var row in rows)
                            GiveUp(row);
                        break;
                    }

                    LogRetrying(_logger, e, rows.Count, delay.TotalMilliseconds);
                    try
                    {
                        await Task.Delay(delay, _time, _abandon.Token);
                    }
                    catch (OperationCanceledException)
                    {
                        // the shutdown timeout ran out: the next attempt gives up
                    }

                    delay = TimeSpan.FromTicks(Math.Min(delay.Ticks * 2, MaxRetryDelay.Ticks));
                }
            }

            foreach (var (_, done) in batch)
            {
                if (gaveUp is null)
                    done?.TrySetResult();
                else
                    done?.TrySetException(gaveUp);
            }
        }
    }

    private void GiveUp(RequestAuditRow row)
    {
        Interlocked.Increment(ref _unwritten);
        LogUnwritten(_logger, row.ToString());
    }

    private async Task<int> SaveAsync(IReadOnlyList<RequestAuditRow> rows, CancellationToken cancellationToken)
    {
        var written = 0;
        foreach (var byActor in rows.GroupBy(r => r.Actor, StringComparer.Ordinal))
        {
            await using var scope = _scopes.CreateAsyncScope();
            scope.ServiceProvider.GetRequiredService<ActorContext>().Set(byActor.Key);
            var db = scope.ServiceProvider.GetRequiredService<MessagingDbContext>();

            var ends = byActor.OfType<RequestEndRow>().Select(r => r.CorrelationId).Distinct().ToList();
            var existingEnds = ends.Count == 0
                ? []
                : (await db.RequestEnds.AsNoTracking().Where(e => ends.Contains(e.CorrelationId)).Select(e => e.CorrelationId).ToListAsync(cancellationToken)).ToHashSet();

            var positions = byActor.OfType<LateReplyRow>().Where(r => r.Position is not null).Select(r => r.Position!.Value).Distinct().ToList();
            var existingPositions = new HashSet<(Guid, long)>();
            foreach (var partition in positions.GroupBy(p => p.PartitionId))
            {
                var offsets = partition.Select(p => p.Offset).ToList();
                foreach (var offset in await db.LateReplyPositions.AsNoTracking()
                             .Where(p => p.InboxPartitionId == partition.Key && offsets.Contains(p.InboxOffset))
                             .Select(p => p.InboxOffset)
                             .ToListAsync(cancellationToken))
                {
                    existingPositions.Add((partition.Key, offset));
                }
            }

            var unstored = byActor.OfType<LateReplyRow>().Where(r => r.Position is null).ToList();
            var existingUnstored = new HashSet<(Guid, string, string)>();
            var unstoredIds = unstored.Select(r => r.CorrelationId).Distinct().ToList();
            if (unstoredIds.Count > 0)
            {
                foreach (var key in await db.UnstoredLateReplies.AsNoTracking()
                             .Where(u => unstoredIds.Contains(u.CorrelationId))
                             .Select(u => new { u.CorrelationId, u.ReasonCode, u.RepliedBy })
                             .ToListAsync(cancellationToken))
                {
                    existingUnstored.Add((key.CorrelationId, key.ReasonCode, key.RepliedBy));
                }
            }

            var skips = byActor.OfType<CancelledSkipRow>().ToList();
            var existingSkips = new HashSet<(Guid, Guid, long)>();
            foreach (var group in skips.GroupBy(s => (s.GroupId, s.PartitionId)))
            {
                var offsets = group.Select(s => s.Offset).ToList();
                foreach (var offset in await db.CancelledRequestSkips.AsNoTracking()
                             .Where(s => s.GroupId == group.Key.GroupId && s.PartitionId == group.Key.PartitionId && offsets.Contains(s.Offset))
                             .Select(s => s.Offset)
                             .ToListAsync(cancellationToken))
                {
                    existingSkips.Add((group.Key.GroupId, group.Key.PartitionId, offset));
                }
            }

            foreach (var row in byActor)
            {
                var at = DateTimeOffset.FromUnixTimeMilliseconds(row.AtMs).UtcDateTime;
                switch (row)
                {
                    case RequestEndRow end when existingEnds.Add(end.CorrelationId):
                        db.RequestEnds.Add(new RequestEnd
                        {
                            CorrelationId = end.CorrelationId,
                            EndCode = end.EndCode,
                            Actor = end.Actor,
                            At = at,
                            InboxId = end.InboxId,
                            TargetKindCode = DelayFormat.Code(end.TargetKind),
                            TargetId = end.TargetId,
                            TimeoutMs = end.TimeoutMs,
                        });
                        written++;
                        break;
                    case LateReplyRow { Position: { } stored } late when existingPositions.Add(stored):
                        {
                            var id = AddLateReply(db, late, at);
                            if (late.RepliedBy is { } repliedBy)
                                db.LateReplyResponders.Add(new LateReplyResponder { LateReplyId = id, RepliedBy = Truncate(repliedBy) });
                            db.LateReplyPositions.Add(new LateReplyPosition { LateReplyId = id, InboxPartitionId = stored.PartitionId, InboxOffset = stored.Offset });
                            written++;
                            break;
                        }

                    case LateReplyRow { Position: null } late when existingUnstored.Add(UnstoredKey(late)):
                        {
                            var id = AddLateReply(db, late, at);
                            db.UnstoredLateReplies.Add(new UnstoredLateReply { LateReplyId = id, CorrelationId = late.CorrelationId, ReasonCode = late.ReasonCode, RepliedBy = UnstoredKey(late).RepliedBy });
                            written++;
                            break;
                        }

                    case CancelledSkipRow skip when existingSkips.Add((skip.GroupId, skip.PartitionId, skip.Offset)):
                        db.CancelledRequestSkips.Add(new CancelledRequestSkip
                        {
                            Id = BrokerIds.New(DateTimeOffset.FromUnixTimeMilliseconds(skip.AtMs)),
                            CorrelationId = skip.CorrelationId,
                            GroupId = skip.GroupId,
                            PartitionId = skip.PartitionId,
                            Offset = skip.Offset,
                            Actor = skip.Actor,
                            At = at,
                        });
                        written++;
                        break;
                }
            }

            await db.SaveChangesAsync(cancellationToken);
        }

        Interlocked.Add(ref _written, written);
        return written;
    }

    private static Guid AddLateReply(MessagingDbContext db, LateReplyRow late, DateTime at)
    {
        var id = BrokerIds.New(DateTimeOffset.FromUnixTimeMilliseconds(late.AtMs));
        db.LateReplies.Add(new LateReply { Id = id, CorrelationId = late.CorrelationId, ReasonCode = late.ReasonCode, Actor = late.Actor, At = at, InboxId = late.InboxId });
        return id;
    }

    /// <summary>The natural key of a late reply that was never stored; such a reply always came with a responder (<c>__rpc.replied-by</c>).</summary>
    private static (Guid CorrelationId, string ReasonCode, string RepliedBy) UnstoredKey(LateReplyRow late) =>
        (late.CorrelationId, late.ReasonCode, Truncate(late.RepliedBy ?? throw new InvalidOperationException($"Late reply {late.CorrelationId} was never stored, so it came with a responder.")));

    private static string Truncate(string text) => text.Length <= 256 ? text : text[..256];

    /// <summary>Without a <see cref="StopAsync"/> first (the host was not stopped), gives up the queued rows at once (each logged), so disposal never hangs.</summary>
    public async ValueTask DisposeAsync()
    {
        _queue.Writer.TryComplete();
        await _abandon.CancelAsync();
        await _writer;
        _abandon.Dispose();
    }

    [LoggerMessage(Level = LogLevel.Warning, Message = "Writing {Count} request/reply audit rows failed; retrying in {DelayMs} ms.")]
    private static partial void LogRetrying(ILogger logger, Exception exception, int count, double delayMs);

    [LoggerMessage(Level = LogLevel.Error, Message = "Writing {Count} request/reply audit rows failed and the shutdown timeout ran out: each is logged next.")]
    private static partial void LogGaveUp(ILogger logger, Exception exception, int count);

    [LoggerMessage(Level = LogLevel.Error, Message = "Request/reply audit row not written: {Row}")]
    private static partial void LogUnwritten(ILogger logger, string row);
}
