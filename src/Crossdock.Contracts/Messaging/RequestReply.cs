using Crossdock.Contracts.Wire;

namespace Crossdock.Contracts.Messaging;

/// <summary>
/// A request (MSG 8): a wire message sent to a topic, a queue or an exchange, answered by one <typeparamref name="TReply"/>.
/// Requests and replies are Contracts types, so a module that sends a request never references the module that answers it.
/// </summary>
public interface IRequest<TReply> : IWireMessage
    where TReply : notnull, IWireMessage;

/// <summary>Where a request is published: its responders are the consumer groups that read that target.</summary>
public abstract record RequestTarget
{
    private RequestTarget()
    {
    }

    /// <summary>A topic, by name. <paramref name="Key"/> routes the request to a partition (null: any partition).</summary>
    public sealed record Topic(string Name, byte[]? Key = null) : RequestTarget;

    /// <summary>A queue, by name (published through the default exchange).</summary>
    public sealed record Queue(string Name) : RequestTarget;

    /// <summary>An exchange, by name, with the routing key: routed by its bindings.</summary>
    public sealed record Exchange(string Name, string RoutingKey) : RequestTarget;
}

/// <summary>The priority lane of a request sent to a queue with lanes (MSG 7). A topic has no lanes: only Normal is allowed there.</summary>
public enum RequestLane
{
    High = 0,
    Normal = 1,
    Low = 2,
}

/// <summary>Options of a request. The time to live is always the request's timeout, so it is not an option.</summary>
public sealed record SendOptions(RequestLane Lane = RequestLane.Normal);

public enum RequestErrorCode
{
    /// <summary>No reply arrived before the timeout. A reply that comes later is recorded and never delivered.</summary>
    TimedOut,

    /// <summary>The request was cancelled. A reply that comes later is recorded and never delivered.</summary>
    Cancelled,

    /// <summary>The topic, queue or exchange does not exist (or is internal).</summary>
    TargetNotFound,

    /// <summary>The timeout is not a positive whole number of milliseconds, or it is above the configured maximum.</summary>
    InvalidTimeout,

    /// <summary>The requester instance's inbox expired (no heartbeat within the session timeout): attach again.</summary>
    InboxExpired,

    /// <summary>A live requester instance already has this instance id.</summary>
    InboxInUse,

    /// <summary>The broker stopped while the caller waited.</summary>
    Stopped,

    /// <summary>The reply's bytes are not a valid <c>TReply</c> (wrong type, unsupported version or bad bytes).</summary>
    ReplyUndecodable,

    /// <summary>The target refused the request (for example no queue matched it, or it does not fit a segment).</summary>
    PublishFailed,

    /// <summary>The responders gave up on the request after their retry policy's most attempts: it is in a dead-letter queue.</summary>
    DeadLettered,

    /// <summary>The requester instance's reply inbox could not be created (its topic or its row failed): nothing was sent; try again.</summary>
    InboxUnavailable,
}

/// <summary>An expected failure of a request. <see cref="CorrelationId"/> is the request's id (assigned before anything is checked).</summary>
public sealed record RequestError(RequestErrorCode Code, string Message, Guid CorrelationId);

/// <summary>A request that was sent: its correlation id, its deadline, the reply to await, and a way to cancel it.</summary>
public interface IPendingRequest<TReply>
    where TReply : notnull, IWireMessage
{
    Guid CorrelationId { get; }

    /// <summary>When the request times out (the broker's clock). It also expires for responders at this instant.</summary>
    DateTimeOffset Deadline { get; }

    /// <summary>Ends once: with the reply, or with a typed error (timed out, cancelled, dead-lettered, ...). Never throws for an expected failure.</summary>
    Task<Result<TReply, RequestError>> Reply { get; }

    /// <summary>
    /// Cancels the request: the caller's wait ends at once with <see cref="RequestErrorCode.Cancelled"/>, a responder that has
    /// not received it never will, and one that has can see it is cancelled. True when it was cancelled; false when its wait
    /// had already ended.
    /// </summary>
    Task<Result<bool, RequestError>> CancelAsync(CancellationToken cancellationToken = default);
}

/// <summary>
/// Sends requests and waits for their replies (MSG 8). Every request has a timeout (no default, no waiting forever) and gets
/// a typed error, not an exception, when it fails in an expected way. The actor of the caller's scope is recorded with a
/// cancellation.
/// </summary>
public interface IRequester
{
    /// <summary>Sends a request and returns at once with its handle; await <see cref="IPendingRequest{TReply}.Reply"/> for the reply.</summary>
    Task<Result<IPendingRequest<TReply>, RequestError>> SendAsync<TRequest, TReply>(
        RequestTarget target, TRequest request, TimeSpan timeout, SendOptions? options = null, CancellationToken cancellationToken = default)
        where TRequest : IRequest<TReply>
        where TReply : notnull, IWireMessage;

    /// <summary>
    /// Sends a request and waits for its reply. Cancelling <paramref name="cancellationToken"/> cancels the request and returns
    /// <see cref="RequestErrorCode.Cancelled"/>.
    /// </summary>
    Task<Result<TReply, RequestError>> RequestAsync<TRequest, TReply>(
        RequestTarget target, TRequest request, TimeSpan timeout, SendOptions? options = null, CancellationToken cancellationToken = default)
        where TRequest : IRequest<TReply>
        where TReply : notnull, IWireMessage;
}
