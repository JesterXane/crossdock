using Crossdock.Wire.Events;
using Crossdock.Wire.Requests;
using Crossdock.Eventing.Wire;
using Crossdock.Infrastructure.ChangeLog;
using Crossdock.Infrastructure.Keys;
using Microsoft.EntityFrameworkCore;
using Microsoft.Extensions.DependencyInjection;
using Microsoft.Extensions.Hosting;
using Microsoft.Extensions.Logging;

namespace Crossdock.Eventing.Inbox;

/// <summary>
/// MSG 9: runs one event handler of a consuming module (hosted; one per handler). It subscribes the handler (its own queue
/// and consumer group, <c>&lt;module&gt;.&lt;handler&gt;</c>, bound to the event), then handles each delivery in a transaction of
/// its own.
/// </summary>
/// <remarks>
/// <para>
/// <b>Per delivery.</b> A new DI scope (actor <c>system:event-handler:&lt;module&gt;.&lt;handler&gt;</c>, with the event's correlation
/// id); a transaction; if the inbox has (handler, message id), nothing runs: the copy's queue position is recorded (if it is
/// new), the transaction commits and the delivery is acked (a duplicate). Otherwise the payload is decoded, the handler
/// runs, the inbox message and the copy's position are added, the changes are saved and the transaction commits; then the
/// delivery is acked. Handling the same event twice has no extra effect (rule 4).
/// </para>
/// <para>
/// <b>Failures.</b> The handler throws: the transaction rolls back and the delivery is nacked as retryable (MSG 5 backoff;
/// after the most attempts it is in the handler's dead-letter queue). The payload cannot be decoded: nacked as not retryable,
/// straight to the dead-letter queue with the reason. A crash between the commit and the ack redelivers the event, and the
/// inbox skips it. Anything else that throws (the database is locked, the subscription broke) never stops the host: the
/// runner logs it, leaves the consumer group (so its leased deliveries are delivered again, without using up an attempt),
/// waits 100 ms doubling to 30 s while failures repeat, and joins again.
/// </para>
/// <para>
/// <b>Order.</b> The record key is the aggregate id, so the broker delivers one aggregate's events one at a time, in order.
/// </para>
/// <para>
/// <b>Pruning.</b> Every prune interval (1 min), the positions the handler's queue and dead-letter queue can no longer deliver
/// again are deleted, through the change log: those below each partition's retained log start, which no retry, redelivery,
/// rewind or redrive can reach. Positions in partitions the queue does not report are kept. A message is forgotten once
/// it has no position left and was handled longer ago than the prune grace (<c>&lt;Module&gt;:Inbox:PruneGrace</c>, by default
/// the queue's retention), so a copy appended but not yet delivered when the first copy's segment went still finds it; a
/// queue that deletes nothing by age keeps every message.
/// </para>
/// </remarks>
public sealed partial class InboxHandlerRunner<TContext, TEvent, THandler>(
    IServiceScopeFactory scopes, IEventSubscriber subscriber, InboxHandlerSettings<TEvent, THandler> settings, IEventingProbe probe, TimeProvider time,
    ILogger<InboxHandlerRunner<TContext, TEvent, THandler>> logger) : BackgroundService
    where TContext : ChangeLoggedDbContext
    where TEvent : class, IEvent
    where THandler : class, IEventHandler<TEvent>
{
    private const int PruneBatch = 500;
    private static readonly TimeSpan RetryWait = TimeSpan.FromSeconds(1);

    private readonly InboxOptions _options = settings.Options;
    private readonly SemaphoreSlim _pruneGate = new(1, 1);
    private Guid _handlerId;
    private IEventSubscription? _subscription;

    /// <summary><c>&lt;consumer module&gt;.&lt;handler name&gt;</c>: the queue, the consumer group and the probe's name of this handler.</summary>
    public string Name => $"{_options.Module}.{THandler.HandlerName}";

    /// <summary>The actor of the handler's changes: <c>system:event-handler:&lt;module&gt;.&lt;handler&gt;</c>.</summary>
    public string Actor => "system:event-handler:" + Name;

    /// <summary>The producing module the handler reads <typeparamref name="TEvent"/> from.</summary>
    public string SourceModule => settings.SourceModule;

    protected override async Task ExecuteAsync(CancellationToken stoppingToken)
    {
        var failures = 0;
        var nextPrune = time.GetUtcNow() + _options.PruneInterval;
        try
        {
            while (!stoppingToken.IsCancellationRequested)
            {
                var leaveOnFailure = false;
                try
                {
                    if (_handlerId == Guid.Empty)
                        _handlerId = await EnsureHandlerAsync(stoppingToken);
                    var subscription = _subscription ??= await SubscribeAsync(stoppingToken);

                    leaveOnFailure = true; // from here a failure may leave deliveries leased to this member
                    var polled = await subscription.PollAsync(_options.PollBatch, _options.PollWait, stoppingToken);
                    if (polled.IsFailure)
                    {
                        LogPollFailed(logger, Name, polled.Error.Code, polled.Error.Message);
                        if (polled.Error.Code == EventSubscribeErrorCode.Gone)
                            await LeaveAsync();
                        await Task.Delay(RetryWait, time, stoppingToken);
                        continue;
                    }

                    foreach (var delivery in polled.Value)
                        await HandleAsync(subscription, delivery, stoppingToken);
                    leaveOnFailure = false;
                    failures = 0;

                    if (time.GetUtcNow() >= nextPrune)
                    {
                        nextPrune = time.GetUtcNow() + _options.PruneInterval;
                        await PruneAsync(stoppingToken);
                    }
                }
                catch (Exception e) when (e is not OperationCanceledException || !stoppingToken.IsCancellationRequested)
                {
                    // Not a handler failure (those are nacked in HandleAsync): the database or the broker threw. The host goes on.
                    failures++;
                    var backoff = _options.Backoff(failures);
                    LogRunFailed(logger, Name, failures, backoff.TotalMilliseconds, e);
                    if (leaveOnFailure)
                        await LeaveAsync(); // its leased deliveries are delivered again; it joins again after the wait
                    await Task.Delay(backoff, time, stoppingToken);
                }
            }
        }
        catch (OperationCanceledException) when (stoppingToken.IsCancellationRequested)
        {
            // Stopping: a delivery being handled was rolled back and is delivered again later.
        }
        finally
        {
            await LeaveAsync();
        }
    }

    /// <summary>
    /// Deletes the inbox positions the handler's queue and dead-letter queue can no longer deliver again; then forgets every
    /// message left with no position that was handled longer ago than the prune grace (by default the queue's retention: a
    /// copy appended but not yet delivered is gone by then); returns how many messages. Runs every prune interval; public so
    /// tests can run it at once. Nothing happens before the handler has subscribed.
    /// </summary>
    public async Task<int> PruneAsync(CancellationToken cancellationToken = default)
    {
        if (_subscription is not { } subscription)
            return 0;
        await _pruneGate.WaitAsync(cancellationToken);
        try
        {
            var positions = await subscription.RedeliverableFromAsync(cancellationToken);
            if (positions.IsFailure)
            {
                LogPollFailed(logger, Name, positions.Error.Code, positions.Error.Message);
                return 0;
            }

            var grace = _options.PruneGrace;
            if (grace is null)
            {
                var retention = await subscription.QueueRetentionAsync(cancellationToken);
                if (retention.IsFailure)
                {
                    LogPollFailed(logger, Name, retention.Error.Code, retention.Error.Message);
                    return 0;
                }

                grace = retention.Value;
            }

            foreach (var position in positions.Value)
                await PrunePositionsAsync(position, cancellationToken);

            // A queue that deletes nothing by age (TimeSpan.MaxValue): a copy may wait undelivered for ever, so no message is forgotten.
            var now = time.GetUtcNow().UtcDateTime;
            if (grace is not { } g || now - DateTime.MinValue <= g)
                return 0;
            var pruned = await ForgetAsync(now - g, cancellationToken);
            if (pruned > 0)
                probe.Pruned(Name, pruned);
            return pruned;
        }
        finally
        {
            _pruneGate.Release();
        }
    }

    /// <summary>Deletes the positions of one partition below its retained log start, a batch per transaction.</summary>
    private async Task PrunePositionsAsync(RedeliverablePosition position, CancellationToken cancellationToken)
    {
        var (handlerId, partition, below) = (_handlerId, position.QueuePartitionId, position.Offset);
        while (true)
        {
            await using var scope = scopes.CreateAsyncScope();
            scope.ServiceProvider.GetRequiredService<ActorContext>().Set(Actor);
            var db = scope.ServiceProvider.GetRequiredService<TContext>();
            await using var transaction = await db.Database.BeginTransactionAsync(cancellationToken);
            var stale = await db.Set<InboxMessagePosition>()
                .Where(p => p.HandlerId == handlerId && p.QueuePartitionId == partition && p.QueueOffset < below)
                .OrderBy(p => p.QueueOffset)
                .Take(PruneBatch)
                .ToListAsync(cancellationToken);
            if (stale.Count == 0)
                return;

            db.RemoveRange(stale);
            await db.SaveChangesAsync(cancellationToken);
            await transaction.CommitAsync(cancellationToken);
            if (stale.Count < PruneBatch)
                return;
        }
    }

    /// <summary>
    /// Forgets the messages handled before <paramref name="handledBefore"/> that have no position left (no copy of them can be
    /// delivered again from a position the inbox knows), a batch per transaction; returns how many. A copy recorded meanwhile
    /// by another instance of the handler makes the delete fail on the position's foreign key, and the next prune retries.
    /// </summary>
    private async Task<int> ForgetAsync(DateTime handledBefore, CancellationToken cancellationToken)
    {
        var forgotten = 0;
        var handlerId = _handlerId;
        while (true)
        {
            await using var scope = scopes.CreateAsyncScope();
            scope.ServiceProvider.GetRequiredService<ActorContext>().Set(Actor);
            var db = scope.ServiceProvider.GetRequiredService<TContext>();
            await using var transaction = await db.Database.BeginTransactionAsync(cancellationToken);
            var positions = db.Set<InboxMessagePosition>();
            var messages = await db.Set<InboxMessage>()
                .Where(m => m.HandlerId == handlerId && m.HandledAt < handledBefore
                    && !positions.Any(p => p.HandlerId == handlerId && p.MessageId == m.MessageId))
                .OrderBy(m => m.HandledAt)
                .Take(PruneBatch)
                .ToListAsync(cancellationToken);
            if (messages.Count == 0)
                return forgotten;

            db.RemoveRange(messages);
            await db.SaveChangesAsync(cancellationToken);
            await transaction.CommitAsync(cancellationToken);
            forgotten += messages.Count;
            if (messages.Count < PruneBatch)
                return forgotten;
        }
    }

    private async Task HandleAsync(IEventSubscription subscription, EventDelivery delivery, CancellationToken cancellationToken)
    {
        await using (var scope = scopes.CreateAsyncScope())
        {
            scope.ServiceProvider.GetRequiredService<ActorContext>().Set(Actor, delivery.CorrelationId.ToString("D"));
            var db = scope.ServiceProvider.GetRequiredService<TContext>();
            await using var transaction = await db.Database.BeginTransactionAsync(cancellationToken);
            var (handlerId, messageId) = (_handlerId, delivery.MessageId);
            if (await db.Set<InboxMessage>().AnyAsync(m => m.HandlerId == handlerId && m.MessageId == messageId, cancellationToken))
            {
                // A copy of a handled message: record where it came from, so the message is kept while this copy can still
                // be delivered again (a rewind, a redelivery); then ack it.
                await RecordPositionAsync(db, delivery, cancellationToken);
                await transaction.CommitAsync(cancellationToken);
                LogDuplicate(logger, Name, delivery.MessageId, delivery.Attempt);
                await AckAsync(subscription, delivery);
                probe.DuplicateSkipped(Name, delivery);
                return;
            }

            var decoded = WireMessages.Decode<TEvent>(delivery.Payload);
            if (decoded.IsFailure)
            {
                await transaction.RollbackAsync(CancellationToken.None);
                var reason = $"undecodable: {decoded.Error.Code}: {decoded.Error.Message}";
                await NackAsync(subscription, delivery, reason, retryable: false);
                return;
            }

            try
            {
                var context = new EventContext(
                    delivery.MessageId, delivery.CorrelationId, delivery.AggregateId, delivery.AggregateSequence, delivery.OccurredAt, delivery.Attempt, delivery.SourceModule);
                await scope.ServiceProvider.GetRequiredService<THandler>().HandleAsync(decoded.Value, context, cancellationToken);
                db.Add(new InboxMessage { HandlerId = handlerId, MessageId = messageId, HandledAt = time.GetUtcNow().UtcDateTime });
                db.Add(PositionOf(delivery));
                await db.SaveChangesAsync(cancellationToken);
                await transaction.CommitAsync(cancellationToken);
            }
            catch (OperationCanceledException) when (cancellationToken.IsCancellationRequested)
            {
                throw; // stopping: the transaction rolls back when disposed; the delivery is redelivered after the member leaves
            }
            catch (Exception e)
            {
                await transaction.RollbackAsync(CancellationToken.None);
                LogHandlerFailed(logger, Name, delivery.MessageId, delivery.Attempt, e);
                await NackAsync(subscription, delivery, $"{e.GetType().Name}: {e.Message}", retryable: true);
                return;
            }
        }

        // After the commit: a crash before this ack redelivers the event, and the inbox skips it.
        await AckAsync(subscription, delivery);
        probe.Handled(Name, delivery);
    }

    /// <summary>Adds the delivery's position, unless it is recorded already (a rewind or a redelivery of the same copy).</summary>
    private async Task RecordPositionAsync(TContext db, EventDelivery delivery, CancellationToken cancellationToken)
    {
        var (handlerId, partition, offset) = (_handlerId, delivery.QueuePartitionId, delivery.QueueOffset);
        if (await db.Set<InboxMessagePosition>().AnyAsync(p => p.HandlerId == handlerId && p.QueuePartitionId == partition && p.QueueOffset == offset, cancellationToken))
            return;
        db.Add(PositionOf(delivery));
        await db.SaveChangesAsync(cancellationToken);
    }

    private InboxMessagePosition PositionOf(EventDelivery delivery) => new()
    {
        HandlerId = _handlerId, QueuePartitionId = delivery.QueuePartitionId, QueueOffset = delivery.QueueOffset, MessageId = delivery.MessageId,
    };

    private async Task AckAsync(IEventSubscription subscription, EventDelivery delivery)
    {
        var acked = await subscription.AckAsync(delivery, CancellationToken.None);
        if (acked.IsFailure)
            LogAckFailed(logger, Name, delivery.MessageId, acked.Error.Code, acked.Error.Message);
    }

    private async Task NackAsync(IEventSubscription subscription, EventDelivery delivery, string reason, bool retryable)
    {
        var nacked = await subscription.NackAsync(delivery, reason, retryable, CancellationToken.None);
        if (nacked.IsFailure)
            LogAckFailed(logger, Name, delivery.MessageId, nacked.Error.Code, nacked.Error.Message);
        probe.Failed(Name, delivery, retryable, reason);
    }

    /// <summary>Leaves the consumer group, if subscribed: the deliveries leased to this member are delivered again.</summary>
    private async Task LeaveAsync()
    {
        if (_subscription is not { } subscription)
            return;
        _subscription = null;
        try
        {
            await subscription.DisposeAsync();
        }
        catch (Exception e)
        {
            LogLeaveFailed(logger, Name, e);
        }
    }

    private async Task<IEventSubscription> SubscribeAsync(CancellationToken cancellationToken)
    {
        var request = new EventSubscription(_options.Module, THandler.HandlerName, [new EventSource(settings.SourceModule, [TEvent.WireName])], _options.MaxAttempts);
        while (true)
        {
            var subscribed = await subscriber.SubscribeAsync(request, cancellationToken);
            if (subscribed.IsSuccess)
                return subscribed.Value;
            LogSubscribeFailed(logger, Name, subscribed.Error.Code, subscribed.Error.Message);
            await Task.Delay(RetryWait, time, cancellationToken);
        }
    }

    /// <summary>The handler's id in the inbox, added the first time the handler runs.</summary>
    private async Task<Guid> EnsureHandlerAsync(CancellationToken cancellationToken)
    {
        var name = THandler.HandlerName;
        for (var attempt = 0; ; attempt++)
        {
            await using var scope = scopes.CreateAsyncScope();
            scope.ServiceProvider.GetRequiredService<ActorContext>().Set(Actor);
            var db = scope.ServiceProvider.GetRequiredService<TContext>();
            var existing = await db.Set<InboxHandler>().AsNoTracking().Where(h => h.Name == name).Select(h => (Guid?)h.Id).FirstOrDefaultAsync(cancellationToken);
            if (existing is { } id)
                return id;
            var handler = new InboxHandler { Id = UuidV7.New(time), Name = name };
            db.Add(handler);
            try
            {
                await db.SaveChangesAsync(cancellationToken);
                return handler.Id;
            }
            catch (DbUpdateException) when (attempt < 3)
            {
                // Another runner of the same handler added it first: read it again.
            }
        }
    }

    [LoggerMessage(Level = LogLevel.Information, Message = "{Handler}: event {MessageId} was handled before (attempt {Attempt}); skipped and acked.")]
    private static partial void LogDuplicate(ILogger logger, string handler, Guid messageId, int attempt);

    [LoggerMessage(Level = LogLevel.Warning, Message = "{Handler}: event {MessageId} failed on attempt {Attempt}; rolled back and nacked for a retry.")]
    private static partial void LogHandlerFailed(ILogger logger, string handler, Guid messageId, int attempt, Exception exception);

    [LoggerMessage(Level = LogLevel.Error, Message = "{Handler}: the runner failed ({Failures} in a row); it leaves its consumer group if it was in it, waits {BackoffMs} ms and goes on.")]
    private static partial void LogRunFailed(ILogger logger, string handler, int failures, double backoffMs, Exception exception);

    [LoggerMessage(Level = LogLevel.Warning, Message = "{Handler}: subscribing failed ({Code}: {Reason}); trying again.")]
    private static partial void LogSubscribeFailed(ILogger logger, string handler, EventSubscribeErrorCode code, string reason);

    [LoggerMessage(Level = LogLevel.Warning, Message = "{Handler}: the subscription failed ({Code}: {Reason}).")]
    private static partial void LogPollFailed(ILogger logger, string handler, EventSubscribeErrorCode code, string reason);

    [LoggerMessage(Level = LogLevel.Warning, Message = "{Handler}: leaving the consumer group failed; its leases expire instead.")]
    private static partial void LogLeaveFailed(ILogger logger, string handler, Exception exception);

    [LoggerMessage(Level = LogLevel.Warning, Message = "{Handler}: settling event {MessageId} failed ({Code}: {Reason}); it is delivered again and the inbox decides.")]
    private static partial void LogAckFailed(ILogger logger, string handler, Guid messageId, EventSubscribeErrorCode code, string reason);
}

/// <summary>A handler's options and the module it reads its event from (registered by <c>AddEventHandler</c>, one per event and handler).</summary>
public sealed record InboxHandlerSettings<TEvent, THandler>(InboxOptions Options, string SourceModule)
    where TEvent : class, IEvent
    where THandler : class, IEventHandler<TEvent>;
