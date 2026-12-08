using Crossdock.Contracts.Wire;

namespace Crossdock.Contracts.Messaging;

/// <summary>
/// A domain event (MSG 9): a wire message about one aggregate, written to its module's outbox in the same transaction as the
/// state change and published after the commit. Events are Contracts types, so a module that handles an event never
/// references the module that raised it.
/// </summary>
public interface IEvent : IWireMessage
{
    /// <summary>The kind of aggregate the event is about (for example <c>order</c>), stored with every outbox row.</summary>
    static abstract string AggregateType { get; }

    /// <summary>The aggregate the event is about (every aggregate key is a UUIDv7). Events of one aggregate are delivered in order.</summary>
    Guid AggregateId { get; }
}

/// <summary>
/// Handles one event type in a consuming module. The handler writes through the module's DbContext from its DI scope and
/// never calls SaveChanges: the inbox runner owns the transaction, records the message as handled in it, and commits. A
/// message already handled is skipped, so handling is idempotent (rule 4). An exception rolls the transaction back and the
/// message is retried (MSG 5); after the retry policy's most attempts it is in the handler's dead-letter queue.
/// </summary>
public interface IEventHandler<in TEvent>
    where TEvent : IEvent
{
    /// <summary>The handler's stable name (wire-name rules: lowercase letters and digits in parts joined by '.' or '-'). It names its queue, its consumer group and its inbox key.</summary>
    static abstract string HandlerName { get; }

    Task HandleAsync(TEvent @event, EventContext context, CancellationToken cancellationToken);
}

/// <summary>What the handler knows about the delivered event besides its fields.</summary>
/// <param name="MessageId">The event's id: its outbox row id, kept across republishes (the inbox key with the handler name).</param>
/// <param name="CorrelationId">The correlation id of the transaction that raised the event; the handler's changes are recorded under it.</param>
/// <param name="AggregateId">The aggregate the event is about.</param>
/// <param name="AggregateSequence">The event's position among its aggregate's events, from 1.</param>
/// <param name="OccurredAt">When the event was written to the outbox (the producer's clock).</param>
/// <param name="Attempt">The delivery attempt, from 1.</param>
/// <param name="SourceModule">The module that raised the event.</param>
public sealed record EventContext(
    Guid MessageId, Guid CorrelationId, Guid AggregateId, long AggregateSequence, DateTimeOffset OccurredAt, int Attempt, string SourceModule);

/// <summary>An event read from an outbox, encoded, ready to publish.</summary>
/// <param name="SourceModule">The producing module (its exchange is <c>&lt;module&gt;.events</c>).</param>
/// <param name="MessageId">The outbox row id: the same id on every republish.</param>
/// <param name="EventName">The event's wire name (the routing key).</param>
/// <param name="AggregateId">The record key: per-aggregate order on the consuming side.</param>
/// <param name="AggregateSequence">The event's position among its aggregate's events, from 1.</param>
/// <param name="OccurredAt">When the event was written to the outbox.</param>
/// <param name="CorrelationId">The correlation id of the transaction that wrote it.</param>
/// <param name="Payload">The wire codec bytes (name, version and fields).</param>
public sealed record OutgoingEvent(
    string SourceModule, Guid MessageId, string EventName, Guid AggregateId, long AggregateSequence, DateTimeOffset OccurredAt, Guid CorrelationId, byte[] Payload);

/// <summary>
/// A published event and how many handlers' queues it reached (at least 1: an event no queue is bound to is not published,
/// it fails with <see cref="EventPublishErrorCode.NoRoute"/>).
/// </summary>
public sealed record EventPublished(Guid MessageId, int QueuesReached);

public enum EventPublishErrorCode
{
    /// <summary>The module, the event name or the payload is not valid.</summary>
    Invalid,

    /// <summary>No handler's queue is bound to the event yet: nothing was stored. The outbox keeps it and tries again.</summary>
    NoRoute,

    /// <summary>The broker refused the event (for example it does not fit a segment).</summary>
    Refused,

    /// <summary>The broker is stopping or not available yet: try again.</summary>
    Unavailable,
}

/// <summary>An expected failure to publish an event. Nothing was published when it is returned.</summary>
public sealed record EventPublishError(EventPublishErrorCode Code, string Message);

/// <summary>Publishes outbox events to the broker. Used only by the outbox dispatcher.</summary>
public interface IEventPublisher
{
    Task<Result<EventPublished, EventPublishError>> PublishAsync(OutgoingEvent @event, CancellationToken cancellationToken = default);
}

/// <summary>The events of one producing module that a subscription reads.</summary>
public sealed record EventSource(string Module, IReadOnlyList<string> EventNames);

/// <summary>A handler's subscription: its own queue and consumer group (<c>&lt;consumer module&gt;.&lt;handler name&gt;</c>), bound to every source event.</summary>
/// <param name="ConsumerModule">The consuming module.</param>
/// <param name="HandlerName">The handler's name.</param>
/// <param name="Sources">The producing modules and the event names read from each.</param>
/// <param name="MaxAttempts">The most attempts before a message goes to the handler's dead-letter queue (MSG 5's default, 5).</param>
public sealed record EventSubscription(string ConsumerModule, string HandlerName, IReadOnlyList<EventSource> Sources, int MaxAttempts = EventSubscription.DefaultMaxAttempts)
{
    public const int DefaultMaxAttempts = 5;
}

/// <summary>An event delivered to a subscription. Ack or nack it with the same object.</summary>
/// <param name="MessageId">The event's id (<c>__event.message-id</c>).</param>
/// <param name="EventName">The event's wire name (the routing key).</param>
/// <param name="SourceModule">The producing module (<c>__event.source</c>).</param>
/// <param name="AggregateId">The aggregate (<c>__event.aggregate-id</c>).</param>
/// <param name="AggregateSequence">The event's position in its aggregate (<c>__event.sequence</c>).</param>
/// <param name="OccurredAt">When it was written to the outbox (<c>__event.occurred-at</c>).</param>
/// <param name="CorrelationId">The producer's correlation id (<c>__event.correlation-id</c>).</param>
/// <param name="Attempt">The delivery attempt, from 1.</param>
/// <param name="QueuePartitionId">The partition the delivery came from: a partition of the handler's queue, or of its dead-letter queue for a redriven event. With the offset, the position the inbox records for pruning.</param>
/// <param name="QueueOffset">The delivery's offset in that partition.</param>
/// <param name="Payload">The wire codec bytes.</param>
public sealed record EventDelivery(
    Guid MessageId, string EventName, string SourceModule, Guid AggregateId, long AggregateSequence, DateTimeOffset OccurredAt, Guid CorrelationId,
    int Attempt, Guid QueuePartitionId, long QueueOffset, byte[] Payload)
{
    /// <summary>The broker's handle of the delivery; only the subscription that delivered it reads it.</summary>
    public required object Handle { get; init; }
}

/// <summary>
/// The lowest position a partition a handler reads from (its queue's, or its dead-letter queue's) can still deliver by any
/// means (a retry, a redelivery, a rewind or a redrive): its retained log start. An inbox position below it can never be
/// delivered again.
/// </summary>
public sealed record RedeliverablePosition(Guid QueuePartitionId, long Offset);

public enum EventSubscribeErrorCode
{
    /// <summary>The module, handler or event names are not valid, or the retry attempts are out of range.</summary>
    Invalid,

    /// <summary>The broker refused the queue, exchange, binding or group.</summary>
    Refused,

    /// <summary>The subscription was disposed, or its member left or was replaced.</summary>
    Gone,

    /// <summary>The delivery is no longer leased to this subscription (its lease expired, or it was acked or nacked).</summary>
    LeaseExpired,
}

/// <summary>An expected failure of a subscription call. Nothing was changed when it is returned.</summary>
public sealed record EventSubscribeError(EventSubscribeErrorCode Code, string Message);

/// <summary>A live subscription: one member of the handler's consumer group. Disposing it leaves the group.</summary>
public interface IEventSubscription : IAsyncDisposable
{
    /// <summary>Waits up to <paramref name="wait"/> for deliveries (at most one per aggregate at a time); empty when none came.</summary>
    Task<Result<IReadOnlyList<EventDelivery>, EventSubscribeError>> PollAsync(int max, TimeSpan wait, CancellationToken cancellationToken = default);

    Task<Result<bool, EventSubscribeError>> AckAsync(EventDelivery delivery, CancellationToken cancellationToken = default);

    /// <summary>
    /// Gives the delivery back as a failed attempt. Retryable: delivered again after the retry backoff, and dead-lettered at
    /// the most attempts. Not retryable: dead-lettered now, with <paramref name="reason"/>.
    /// </summary>
    Task<Result<bool, EventSubscribeError>> NackAsync(EventDelivery delivery, string reason, bool retryable, CancellationToken cancellationToken = default);

    /// <summary>
    /// Per partition the handler's deliveries can come from (every partition of its queue, and of its dead-letter queues, from
    /// which a redrive delivers), the lowest position that can still be delivered to it, even after a rewind or a redrive.
    /// </summary>
    Task<Result<IReadOnlyList<RedeliverablePosition>, EventSubscribeError>> RedeliverableFromAsync(CancellationToken cancellationToken = default);

    /// <summary>
    /// The handler queue's time retention: how long the broker keeps a copy before it may delete it by age;
    /// <see cref="TimeSpan.MaxValue"/> when the queue deletes nothing by age (no delete cleanup policy). The inbox keeps a handled message at least this long after
    /// handling it, for a copy that was appended but not yet delivered.
    /// </summary>
    Task<Result<TimeSpan, EventSubscribeError>> QueueRetentionAsync(CancellationToken cancellationToken = default);
}

/// <summary>Opens subscriptions for event handlers. Used only by the inbox handler runner.</summary>
public interface IEventSubscriber
{
    Task<Result<IEventSubscription, EventSubscribeError>> SubscribeAsync(EventSubscription subscription, CancellationToken cancellationToken = default);
}
