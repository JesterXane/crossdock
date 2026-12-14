using Crossdock.Kernel;
using Crossdock.Resilience;
using Crossdock.Wire.Events;
using Crossdock.Wire.Requests;
using Crossdock.Infrastructure.ChangeLog;
using Microsoft.EntityFrameworkCore;
using Microsoft.Extensions.DependencyInjection;
using Microsoft.Extensions.Hosting;
using Microsoft.Extensions.Logging;

namespace Crossdock.Eventing.Outbox;

/// <summary>
/// MSG 9: publishes a module's committed outbox events to the broker (hosted; one per module DbContext).
/// </summary>
/// <remarks>
/// <para>
/// <b>Wake-up.</b> A commit that wrote outbox rows sets the module's <see cref="OutboxSignal{TContext}"/>; with no signal the
/// dispatcher looks anyway every poll interval (1 s), so a signal lost to a crash only delays an event.
/// </para>
/// <para>
/// <b>A pass.</b> The outbox is read in pages of the batch size (500) by message id (UUIDv7: oldest first). For each aggregate
/// in a page that is not held, its waiting events are read in sequence order (through the unique (AggregateId,
/// AggregateSequence) index) and published one at a time; the published ones are deleted, with their rows, in one
/// transaction per batch. The change log keeps their history.
/// </para>
/// <para>
/// <b>Per-aggregate order and holds.</b> One aggregate's events are published one at a time, in sequence order. A failed
/// publish (no handler bound yet, the broker refused it, or it is unavailable), or any exception while one of its events is
/// read, rebuilt or published, holds that aggregate: its later events wait with it, for a backoff of 100 ms doubling to
/// 30 s, while every other aggregate continues. The events of the aggregate the broker already has are deleted in any case.
/// A hold whose aggregate has no events left is dropped at the end of the pass.
/// </para>
/// <para>
/// <b>Resilience.</b> Each publish runs through the process's resilience pipeline for the broker (dependency
/// <c>messaging</c>, policy <c>outbox-publish</c>; ARCH 13, wiki ARCH-Resilience-Policy-Format): a bulkhead, a breaker and
/// an attempt timeout, with no retry, since the outbox already tries again. Only outages count against the breaker
/// (decision 33): <see cref="EventPublishErrorCode.Unavailable"/> and a thrown exception. A call the pipeline rejects
/// (breaker open, bulkhead full) is held like an unavailable broker, and its event stays in the outbox.
/// </para>
/// <para>
/// <b>Versions.</b> Each row is published as the version it was written as (its own tables, <c>outbox_event_&lt;name&gt;_v&lt;N&gt;</c>);
/// consumers read older versions through the MSG 8 upgraders.
/// </para>
/// <para>
/// <b>At least once.</b> A crash after the broker has an event and before its row is deleted publishes it again with the same
/// message id; the handlers' inboxes drop the duplicate.
/// </para>
/// </remarks>
public sealed partial class OutboxDispatcher<TContext>(
    IServiceScopeFactory scopes, OutboxSignal<TContext> signal, OutboxDispatcherSettings<TContext> settings, IEventPublisher publisher, IEventingProbe probe,
    [FromKeyedServices(EventingServiceCollectionExtensions.BrokerDependency)] ResilienceDependency pipeline,
    TimeProvider time, ILogger<OutboxDispatcher<TContext>> logger) : BackgroundService
    where TContext : ChangeLoggedDbContext
{
    private readonly OutboxOptions _options = settings.Options;
    private readonly Dictionary<Guid, Hold> _holds = [];
    private DateTimeOffset _lastPassStarted = DateTimeOffset.MinValue;

    /// <summary>The actor of the dispatcher's deletes: <c>system:outbox:&lt;module&gt;</c>.</summary>
    public string Actor => "system:outbox:" + _options.Module;

    /// <summary>The aggregates held now (for tests and demos).</summary>
    public IReadOnlyCollection<Guid> Held
    {
        get
        {
            lock (_holds)
                return [.. _holds.Keys];
        }
    }

    protected override async Task ExecuteAsync(CancellationToken stoppingToken)
    {
        while (!stoppingToken.IsCancellationRequested)
        {
            signal.Reset();
            try
            {
                await DispatchOnceAsync(stoppingToken);
            }
            catch (OperationCanceledException) when (stoppingToken.IsCancellationRequested)
            {
                return;
            }
            catch (Exception e)
            {
                LogPassFailed(logger, _options.Module, e);
            }

            try
            {
                await signal.WaitAsync(NextWait(), time, stoppingToken);
            }
            catch (OperationCanceledException) when (stoppingToken.IsCancellationRequested)
            {
                return;
            }
        }
    }

    /// <summary>One pass over the outbox: publishes every waiting event of every aggregate not held. Returns how many were published.</summary>
    public async Task<int> DispatchOnceAsync(CancellationToken cancellationToken = default)
    {
        var passStarted = time.GetUtcNow();
        lock (_holds)
            _lastPassStarted = passStarted;
        var published = 0;
        var cursor = Guid.Empty;
        var visited = new HashSet<Guid>();
        while (true)
        {
            List<(Guid Id, Guid AggregateId)> page;
            await using (var scope = scopes.CreateAsyncScope())
            {
                var db = scope.ServiceProvider.GetRequiredService<TContext>();
                var after = cursor;
                page = [.. (await db.Set<OutboxMessage>().AsNoTracking()
                    .Where(m => m.Id.CompareTo(after) > 0)
                    .OrderBy(m => m.Id)
                    .Take(_options.BatchSize)
                    .Select(m => new { m.Id, m.AggregateId })
                    .ToListAsync(cancellationToken)).Select(m => (m.Id, m.AggregateId))];
            }

            cursor = page.Count > 0 ? page[^1].Id : cursor;
            foreach (var aggregate in page.Select(p => p.AggregateId))
            {
                if (!visited.Add(aggregate) || IsHeld(aggregate))
                    continue;
                published += await DispatchAggregateAsync(aggregate, cancellationToken);
            }

            if (page.Count < _options.BatchSize)
                break;
        }

        DropStaleHolds(passStarted);
        return published;
    }

    /// <summary>
    /// Publishes one aggregate's waiting events in sequence order, until they are all published or one fails. Any failure
    /// (a publish error, or an exception reading, rebuilding or publishing an event) holds the aggregate; the events the
    /// broker already has are deleted whatever happens, so they are not published again.
    /// </summary>
    private async Task<int> DispatchAggregateAsync(Guid aggregate, CancellationToken cancellationToken)
    {
        var published = 0;
        while (true)
        {
            await using var scope = scopes.CreateAsyncScope();
            scope.ServiceProvider.GetRequiredService<ActorContext>().Set(Actor);
            var db = scope.ServiceProvider.GetRequiredService<TContext>();
            var done = new List<(OutboxMessage Message, List<Dictionary<string, object>> Rows)>();
            var more = false;
            try
            {
                more = await PublishWaitingAsync(db, aggregate, done, cancellationToken);
            }
            catch (Exception e) when (e is not OperationCanceledException || !cancellationToken.IsCancellationRequested)
            {
                // Not an expected publish error: the database, the probe or the publisher threw. Hold the aggregate like a
                // broker that is not available, so the other aggregates go on and this one is tried again after the backoff.
                HoldAggregate(aggregate, null, new EventPublishError(EventPublishErrorCode.Unavailable, $"{e.GetType().Name}: {e.Message}"), e);
            }
            finally
            {
                // The broker has these events: delete them even when a later event failed or the host is stopping.
                if (done.Count > 0)
                    published += await DeleteAsync(db, aggregate, done);
            }

            if (!more || IsHeld(aggregate))
                return published;
        }
    }

    /// <summary>Publishes a page of the aggregate's waiting events; true when a full page went out and more may wait.</summary>
    private async Task<bool> PublishWaitingAsync(TContext db, Guid aggregate, List<(OutboxMessage Message, List<Dictionary<string, object>> Rows)> done, CancellationToken cancellationToken)
    {
        var waiting = await db.Set<OutboxMessage>()
            .Where(m => m.AggregateId == aggregate)
            .OrderBy(m => m.AggregateSequence)
            .Take(_options.BatchSize)
            .ToListAsync(cancellationToken);
        foreach (var message in waiting)
        {
            var (outgoing, rows, problem) = await ReadAsync(db, message, cancellationToken);
            Result<EventPublished, EventPublishError> result;
            if (problem is not null)
            {
                result = Result<EventPublished, EventPublishError>.Failure(problem);
            }
            else
            {
                await probe.BeforePublishAsync(_options.Module, outgoing!, cancellationToken);
                result = await PublishAsync(outgoing!, cancellationToken);
            }

            if (result.IsFailure)
            {
                HoldAggregate(aggregate, message, result.Error, null);
                return false;
            }

            Release(aggregate);

            // A probe that throws here stands for a crash between the broker's ack and the delete: this event is not
            // deleted and is published again (the inbox drops the copy); the ones before it are deleted.
            probe.Published(_options.Module, outgoing!, result.Value);
            done.Add((message, rows));
        }

        return waiting.Count == _options.BatchSize;
    }

    /// <summary>
    /// One publish through the broker's pipeline. A publish error comes back as it was; a call the pipeline ended (rejected,
    /// or its attempt timed out) comes back as <see cref="EventPublishErrorCode.Unavailable"/>; an exception the publisher
    /// threw is rethrown.
    /// </summary>
    private async Task<Result<EventPublished, EventPublishError>> PublishAsync(OutgoingEvent outgoing, CancellationToken cancellationToken)
    {
        try
        {
            return Result<EventPublished, EventPublishError>.Success(await pipeline.ExecuteAsync(
                async ct =>
                {
                    var result = await publisher.PublishAsync(outgoing, ct);
                    return result.IsFailure ? throw new PublishFailedException(result.Error) : result.Value;
                },
                e => (StatusOf(e), null),
                cancellationToken: cancellationToken));
        }
        catch (PublishFailedException e)
        {
            return Result<EventPublished, EventPublishError>.Failure(e.Error);
        }
        catch (ResilienceException e)
        {
            return Result<EventPublished, EventPublishError>.Failure(new EventPublishError(EventPublishErrorCode.Unavailable, e.Message));
        }
    }

    /// <summary>Decision 33: the gRPC status a publish outcome counts as. Only an outage is a breaker failure.</summary>
    internal static uint StatusOf(Exception e) => e is PublishFailedException f
        ? f.Error.Code switch
        {
            EventPublishErrorCode.Unavailable => GrpcCode.Unavailable,
            EventPublishErrorCode.Invalid => GrpcCode.InvalidArgument,
            _ => GrpcCode.FailedPrecondition,
        }
        : GrpcCode.Unknown;

    /// <summary>Deletes published events with their rows, in one transaction; on failure the aggregate is held and they are published again later.</summary>
    private async Task<int> DeleteAsync(TContext db, Guid aggregate, List<(OutboxMessage Message, List<Dictionary<string, object>> Rows)> done)
    {
        try
        {
            foreach (var (message, rows) in done)
            {
                foreach (var row in Enumerable.Reverse(rows))
                    db.Remove(row);
                db.Remove(message);
            }

            await db.SaveChangesAsync(CancellationToken.None);
            return done.Count;
        }
        catch (Exception e)
        {
            HoldAggregate(aggregate, null, new EventPublishError(EventPublishErrorCode.Unavailable, $"deleting published events failed: {e.GetType().Name}: {e.Message}"), e);
            return 0;
        }
    }

    /// <summary>The event of an outbox row, rebuilt from its rows (with the layout of the version it was written as) and encoded; or why it cannot be.</summary>
    private async Task<(OutgoingEvent? Event, List<Dictionary<string, object>> Rows, EventPublishError? Problem)> ReadAsync(
        TContext db, OutboxMessage message, CancellationToken cancellationToken)
    {
        var all = new List<Dictionary<string, object>>();
        if (message.EventVersion is < 1 or > ushort.MaxValue || EventLayout.Find(message.EventName, (ushort)message.EventVersion) is not { } layout)
            return (null, all, new EventPublishError(EventPublishErrorCode.Invalid, $"No event type is mapped for '{message.EventName}' v{message.EventVersion} in this process."));
        var prefix = EventingModel.OutboxPrefixOf(db.Model);
        if (db.Model.FindEntityType(prefix + layout.EventTable.Name) is null)
            return (null, all, new EventPublishError(EventPublishErrorCode.Invalid, $"'{message.EventName}' v{message.EventVersion} is not mapped in {typeof(TContext).Name}: keep it mapped with OutboxEventDraining until its rows drain."));

        var byTable = new Dictionary<EventTable, IReadOnlyList<Dictionary<string, object>>>();
        foreach (var table in layout.Tables)
        {
            var id = message.Id;
            var rows = await db.Set<Dictionary<string, object>>(prefix + table.Name)
                .Where(r => EF.Property<Guid>(r, EventLayout.MessageIdColumn) == id)
                .ToListAsync(cancellationToken);
            byTable[table] = rows;
            all.AddRange(rows);
        }

        try
        {
            var payload = layout.Schema.Encode(layout.Rebuild(byTable));
            var occurredAt = new DateTimeOffset(DateTime.SpecifyKind(message.OccurredAt, DateTimeKind.Utc));
            return (new OutgoingEvent(_options.Module, message.Id, message.EventName, message.AggregateId, message.AggregateSequence, occurredAt, message.CorrelationId, payload), all, null);
        }
        catch (Exception e) when (e is ArgumentException or InvalidOperationException)
        {
            return (null, all, new EventPublishError(EventPublishErrorCode.Invalid, $"Event {message.Id} ('{message.EventName}' v{message.EventVersion}) cannot be rebuilt: {e.Message}"));
        }
    }

    private bool IsHeld(Guid aggregate)
    {
        lock (_holds)
            return _holds.TryGetValue(aggregate, out var hold) && hold.Until > time.GetUtcNow();
    }

    private void HoldAggregate(Guid aggregate, OutboxMessage? message, EventPublishError error, Exception? exception)
    {
        TimeSpan backoff;
        lock (_holds)
        {
            var failures = _holds.TryGetValue(aggregate, out var previous) ? previous.Failures + 1 : 1;
            backoff = _options.Backoff(failures);
            _holds[aggregate] = new Hold(time.GetUtcNow() + backoff, failures);
        }

        if (exception is not null)
            LogHeldOnException(logger, _options.Module, aggregate, backoff.TotalMilliseconds, exception);
        else if (error.Code == EventPublishErrorCode.NoRoute)
            LogNoRoute(logger, _options.Module, message?.EventName ?? "", aggregate, message?.AggregateSequence ?? 0, backoff.TotalMilliseconds);
        else
            LogHeld(logger, _options.Module, message?.EventName ?? "", aggregate, message?.AggregateSequence ?? 0, error.Code, error.Message, backoff.TotalMilliseconds);
        probe.Held(_options.Module, aggregate, error, backoff);
    }

    private void Release(Guid aggregate)
    {
        lock (_holds)
            _holds.Remove(aggregate);
    }

    /// <summary>
    /// Drops the holds that had ended before the pass began and were not renewed by it: the pass found no event of their
    /// aggregate (published by another instance, for example). Kept, they would make every wait end at once.
    /// </summary>
    private void DropStaleHolds(DateTimeOffset passStarted)
    {
        lock (_holds)
        {
            foreach (var (aggregate, hold) in _holds.Where(h => h.Value.Until <= passStarted).ToList())
                _holds.Remove(aggregate);
        }
    }

    /// <summary>
    /// The poll interval, or less when a hold ends sooner; never zero. A hold that ended during the last pass (its aggregate
    /// was skipped while still held) is due now: the wait is then the shortest one, <see cref="MinimumWait"/>. A hold that
    /// had ended before the last pass began does not shorten the wait: that pass had its chance (if it failed, the next try
    /// is at the poll interval, so a failing pass never spins).
    /// </summary>
    private TimeSpan NextWait()
    {
        var wait = _options.PollInterval;
        var now = time.GetUtcNow();
        lock (_holds)
        {
            foreach (var hold in _holds.Values)
            {
                if (hold.Until <= _lastPassStarted)
                    continue;
                var left = hold.Until - now;
                if (left < wait)
                    wait = left < MinimumWait ? MinimumWait : left;
            }
        }

        return wait;
    }

    /// <summary>The shortest wait between passes.</summary>
    public static readonly TimeSpan MinimumWait = TimeSpan.FromMilliseconds(1);

    private sealed record Hold(DateTimeOffset Until, int Failures);

    [LoggerMessage(Level = LogLevel.Error, Message = "The outbox dispatcher of {Module} failed a pass; it tries again at the next poll.")]
    private static partial void LogPassFailed(ILogger logger, string module, Exception exception);

    [LoggerMessage(Level = LogLevel.Warning, Message = "{Module}: publishing the events of aggregate {AggregateId} failed with an exception; the aggregate waits {BackoffMs} ms while the others go on.")]
    private static partial void LogHeldOnException(ILogger logger, string module, Guid aggregateId, double backoffMs, Exception exception);

    [LoggerMessage(Level = LogLevel.Information, Message = "{Module}: no handler is bound to '{EventName}' yet; aggregate {AggregateId} (from sequence {Sequence}) waits {BackoffMs} ms and its events stay in the outbox.")]
    private static partial void LogNoRoute(ILogger logger, string module, string eventName, Guid aggregateId, long sequence, double backoffMs);

    [LoggerMessage(Level = LogLevel.Warning, Message = "{Module}: publishing '{EventName}' of aggregate {AggregateId} (sequence {Sequence}) failed ({Code}: {Reason}); the aggregate waits {BackoffMs} ms.")]
    private static partial void LogHeld(ILogger logger, string module, string eventName, Guid aggregateId, long sequence, EventPublishErrorCode code, string reason, double backoffMs);
}

/// <summary>The dispatcher's options for one module DbContext (registered by <c>AddOutbox</c>).</summary>
public sealed record OutboxDispatcherSettings<TContext>(OutboxOptions Options)
    where TContext : ChangeLoggedDbContext;

/// <summary>A publish error carried through the resilience pipeline as an attempt's outcome.</summary>
internal sealed class PublishFailedException(EventPublishError error) : Exception(error.Message)
{
    public EventPublishError Error { get; } = error;
}
