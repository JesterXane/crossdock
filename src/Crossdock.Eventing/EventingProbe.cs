using Crossdock.Wire.Events;
using Crossdock.Wire.Requests;

namespace Crossdock.Eventing;

/// <summary>
/// What the outbox dispatcher and the inbox handler runners do, as it happens. The app registers <see cref="NoEventingProbe"/>;
/// tests and demos register their own to watch (and, through <see cref="BeforePublishAsync"/>, to hold a publish back).
/// <c>handler</c> is <c>&lt;consumer module&gt;.&lt;handler name&gt;</c>.
/// </summary>
public interface IEventingProbe
{
    /// <summary>Called just before the dispatcher publishes an event; the publish waits for it.</summary>
    Task BeforePublishAsync(string module, OutgoingEvent @event, CancellationToken cancellationToken) => Task.CompletedTask;

    /// <summary>The broker has the event (its outbox row is deleted after this, in the batch's transaction).</summary>
    void Published(string module, OutgoingEvent @event, EventPublished result)
    {
    }

    /// <summary>A publish failed: the aggregate's events wait for <paramref name="backoff"/>.</summary>
    void Held(string module, Guid aggregateId, EventPublishError error, TimeSpan backoff)
    {
    }

    /// <summary>The handler's transaction committed with the event handled.</summary>
    void Handled(string handler, EventDelivery delivery)
    {
    }

    /// <summary>The event was handled before (the inbox has it): nothing ran, the delivery was acked.</summary>
    void DuplicateSkipped(string handler, EventDelivery delivery)
    {
    }

    /// <summary>The delivery failed and was nacked (retryable: retried with backoff; not: dead-lettered now).</summary>
    void Failed(string handler, EventDelivery delivery, bool retryable, string reason)
    {
    }

    /// <summary>The pruner deleted inbox rows the handler's queue can no longer deliver again.</summary>
    void Pruned(string handler, int rows)
    {
    }
}

/// <summary>The app's probe: it watches nothing.</summary>
public sealed class NoEventingProbe : IEventingProbe;
