using Crossdock.Wire.Events;
using Crossdock.Wire.Requests;
using Crossdock.Infrastructure.ChangeLog;
using Crossdock.Infrastructure.Keys;
using Microsoft.EntityFrameworkCore;

namespace Crossdock.Eventing.Outbox;

/// <summary>
/// MSG 9: writes events to the module's outbox, in the caller's unit of work (scoped). <see cref="AddAsync{TEvent}"/> stages
/// the event's header, its rows and its aggregate's next sequence number in <typeparamref name="TContext"/>; the caller's
/// SaveChanges (or its explicit transaction) commits them with the state change, or rolls them back with it. Nothing is
/// published until the commit: then the dispatcher publishes it.
/// </summary>
public sealed class OutboxWriter<TContext>(TContext db, IActorContext actor, TimeProvider time)
    where TContext : ChangeLoggedDbContext
{
    /// <summary>
    /// Stages <paramref name="event"/> and returns its message id (a UUIDv7 on the app's clock). The correlation id is the
    /// scope's (the one the change log records), which must be a GUID. Throws when the event cannot be encoded, is not mapped
    /// in this context as its current version (<c>modelBuilder.OutboxEvent&lt;TEvent&gt;()</c>; a version mapped with
    /// <c>OutboxEventDraining</c> is only published, never written), or its aggregate already has events of another aggregate
    /// type.
    /// </summary>
    public async Task<Guid> AddAsync<TEvent>(TEvent @event, CancellationToken cancellationToken = default)
        where TEvent : class, IEvent
    {
        ArgumentNullException.ThrowIfNull(@event);
        var layout = EventLayout.For<TEvent>();
        var prefix = EventingModel.OutboxPrefixOf(db.Model); // the prefix ApplyOutbox mapped the tables with
        var eventTable = db.Model.FindEntityType(prefix + layout.EventTable.Name)
            ?? throw new InvalidOperationException($"{typeof(TContext).Name} does not map event {typeof(TEvent).Name}: call modelBuilder.OutboxEvent<{typeof(TEvent).Name}>() in OnModelCreating.");
        if (eventTable.FindAnnotation(EventingModel.EventDrainingAnnotation)?.Value is true)
            throw new InvalidOperationException($"{typeof(TContext).Name} maps event '{TEvent.WireName}' v{TEvent.WireVersion} ({typeof(TEvent).Name}) only to drain it: write the current version.");
        if (@event.AggregateId == Guid.Empty)
            throw new ArgumentException($"Event {typeof(TEvent).Name} has no aggregate id.", nameof(@event));
        if (!Guid.TryParse(actor.CorrelationId, out var correlationId))
            throw new InvalidOperationException($"The scope's correlation id '{actor.CorrelationId}' is not a GUID; an event carries it as 16 bytes.");

        // Fail now, not at publish time: an event that cannot be encoded never reaches the outbox.
        _ = layout.Schema.Encode(@event);
        var rows = layout.Split(@event, Guid.Empty);

        var sequence = await db.Set<OutboxAggregateSequence>().FindAsync([@event.AggregateId], cancellationToken);
        if (sequence is null)
        {
            sequence = new OutboxAggregateSequence { AggregateId = @event.AggregateId, AggregateType = TEvent.AggregateType, LastSequence = 1 };
            db.Add(sequence);
        }
        else if (sequence.AggregateType != TEvent.AggregateType)
        {
            throw new InvalidOperationException($"Aggregate {@event.AggregateId} is a '{sequence.AggregateType}', not a '{TEvent.AggregateType}'.");
        }
        else
        {
            sequence.LastSequence++;
        }

        var message = new OutboxMessage
        {
            Id = UuidV7.New(time),
            AggregateId = @event.AggregateId,
            AggregateSequence = sequence.LastSequence,
            EventName = TEvent.WireName,
            EventVersion = TEvent.WireVersion,
            OccurredAt = time.GetUtcNow().UtcDateTime,
            CorrelationId = correlationId,
        };
        db.Add(message);
        foreach (var (table, row) in rows)
        {
            row[EventLayout.MessageIdColumn] = message.Id;
            db.Set<Dictionary<string, object>>(prefix + table.Name).Add(row);
        }

        return message.Id;
    }
}
