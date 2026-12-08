namespace Crossdock.Eventing.Outbox;

/// <summary>
/// The header of an event waiting in a module's outbox (<c>{prefix}outbox_messages</c>). Its fields are in the event's own
/// table (<c>{prefix}outbox_event_&lt;name&gt;_v&lt;version&gt;</c>), keyed by the same id. The row is deleted once the broker has the event;
/// the change log keeps its history.
/// </summary>
public sealed class OutboxMessage
{
    /// <summary>A UUIDv7: the message id every delivery carries (the inbox key), and the dispatcher's scan order.</summary>
    public Guid Id { get; set; }

    /// <summary>The aggregate (a foreign key to its <see cref="OutboxAggregateSequence"/>, which holds the aggregate type).</summary>
    public Guid AggregateId { get; set; }

    /// <summary>The event's position among its aggregate's events, from 1. Unique with <see cref="AggregateId"/>.</summary>
    public long AggregateSequence { get; set; }

    /// <summary>The event's wire name (it names the event's table and is the routing key).</summary>
    public string EventName { get; set; } = "";

    /// <summary>The event's wire version (with the name, the layout of its table).</summary>
    public int EventVersion { get; set; }

    /// <summary>When the event was written (UTC).</summary>
    public DateTime OccurredAt { get; set; }

    /// <summary>The correlation id of the transaction that wrote it (the change log's correlation id).</summary>
    public Guid CorrelationId { get; set; }
}

/// <summary>
/// The last sequence number given to an aggregate's events (<c>{prefix}outbox_aggregate_sequences</c>). Published rows are
/// deleted, so the next number cannot come from the outbox itself. <see cref="LastSequence"/> is a concurrency token: two
/// transactions that raise an event for the same aggregate cannot both take the same number.
/// </summary>
public sealed class OutboxAggregateSequence
{
    public Guid AggregateId { get; set; }

    public string AggregateType { get; set; } = "";

    public long LastSequence { get; set; }
}
