using Crossdock.Contracts;
using Crossdock.Contracts.Wire;
using Crossdock.Eventing.Wire;
using Crossdock.Infrastructure.ChangeLog;
using Crossdock.Messaging.Groups;

namespace Crossdock.Messaging.RequestReply;

internal enum IncomingRequestErrorCode
{
    /// <summary>The delivery is not a request: it has no MSG 8 headers of a version this code reads.</summary>
    NotARequest,

    /// <summary>The request's bytes are not a valid <c>TRequest</c>.</summary>
    Undecodable,

    /// <summary>A shadow group's reply could not be recorded in its result sink (its lease expired, or the member left).</summary>
    ResultRefused,
}

/// <summary>An expected failure of a responder's call. Nothing was sent when it is returned.</summary>
internal sealed record IncomingRequestError(IncomingRequestErrorCode Code, string Message);

/// <summary>Where a responder's reply went.</summary>
internal enum ReplySent
{
    /// <summary>Appended to the requester's inbox.</summary>
    Sent,

    /// <summary>The requester's inbox no longer exists: the reply was recorded as late (INBOX_EXPIRED).</summary>
    InboxGone,

    /// <summary>A shadow group's reply (MSG 6): recorded in its result sink, never sent to the caller.</summary>
    ToResultSink,
}

/// <summary>
/// Opens deliveries as requests for a responder (scoped: the scope's actor is the responder recorded with its replies as
/// <c>__rpc.replied-by</c>).
/// </summary>
internal sealed class RequestDeliveries(RequestReplyBroker broker, IActorContext actor)
{
    private string Actor => actor.Actor ?? throw new InvalidOperationException("A responder needs an actor.");

    /// <summary>The delivery as a request of <typeparamref name="TRequest"/>, or why it is not one.</summary>
    public Result<IncomingRequest<TRequest>, IncomingRequestError> Open<TRequest>(GroupMember member, GroupDelivery delivery)
        where TRequest : IWireMessage
    {
        ArgumentNullException.ThrowIfNull(member);
        ArgumentNullException.ThrowIfNull(delivery);
        if (RpcHeaders.RequestOf(delivery.Message.Headers) is not { } stamp)
            return Fail<TRequest>(IncomingRequestErrorCode.NotARequest, $"The delivery at offset {delivery.Offset} of {delivery.Topic} is not a request.");
        var decoded = WireMessages.Decode<TRequest>(delivery.Message.Value ?? []);
        if (decoded.IsFailure)
            return Fail<TRequest>(IncomingRequestErrorCode.Undecodable, $"Request {stamp.CorrelationId} is not a {TRequest.WireName} v{TRequest.WireVersion}: {decoded.Error.Code}: {decoded.Error.Message}");
        return Result<IncomingRequest<TRequest>, IncomingRequestError>.Success(new IncomingRequest<TRequest>(broker, member, delivery, stamp, decoded.Value, Actor));
    }

    private static Result<IncomingRequest<T>, IncomingRequestError> Fail<T>(IncomingRequestErrorCode code, string message) where T : IWireMessage =>
        Result<IncomingRequest<T>, IncomingRequestError>.Failure(new IncomingRequestError(code, message));
}

/// <summary>
/// A request a responder (a member of an ordinary consumer group) is handling: the decoded request, its correlation id and
/// deadline, whether it was cancelled (<see cref="IsCancelled"/>, or <see cref="Cancelled"/> to stop work at once), and
/// <see cref="ReplyAsync{TReply}"/>. Reply first, then ack the delivery: a crash between the two delivers the request again,
/// and its second reply is recorded as a duplicate, never delivered twice. Dispose it when done.
/// </summary>
internal sealed class IncomingRequest<TRequest> : IDisposable
    where TRequest : IWireMessage
{
    private readonly RequestReplyBroker _broker;
    private readonly GroupMember _member;
    private readonly RequestStamp _stamp;
    private readonly string _actor;
    private bool _disposed;

    internal IncomingRequest(RequestReplyBroker broker, GroupMember member, GroupDelivery delivery, RequestStamp stamp, TRequest request, string actor)
    {
        _broker = broker;
        _member = member;
        _stamp = stamp;
        _actor = actor;
        Delivery = delivery;
        Request = request;
        Cancelled = broker.Cancellations.Watch(stamp.CorrelationId);
    }

    public TRequest Request { get; }

    public GroupDelivery Delivery { get; }

    public Guid CorrelationId => _stamp.CorrelationId;

    /// <summary>The inbox the reply goes to.</summary>
    public Guid ReplyTo => _stamp.ReplyTo;

    /// <summary>When the caller stops waiting (the request's expiry); null only for a request stamped without one.</summary>
    public DateTimeOffset? Deadline => _stamp.ExpiresAtMs is { } ms ? DateTimeOffset.FromUnixTimeMilliseconds(ms) : null;

    /// <summary>True when the caller cancelled the request: stop work, there is nobody to reply to.</summary>
    public bool IsCancelled => _broker.IsCancelled(_stamp.CorrelationId);

    /// <summary>Cancelled when the caller cancels the request (already cancelled when it was before the delivery was opened).</summary>
    public CancellationToken Cancelled { get; }

    /// <summary>
    /// Sends the reply to the caller's inbox (or, for a shadow group, records it in the result sink only). A reply to a caller
    /// that timed out or cancelled is recorded by the broker as late; it never reaches the caller.
    /// </summary>
    public async Task<Result<ReplySent, IncomingRequestError>> ReplyAsync<TReply>(TReply reply, CancellationToken cancellationToken = default)
        where TReply : IWireMessage
    {
        ArgumentNullException.ThrowIfNull(reply);
        var payload = WireMessages.Encode(reply);
        if (Delivery.IsShadow || _member.IsShadow)
        {
            var emitted = await _member.EmitResultAsync(Delivery, RpcHeaders.EncodeGuid(CorrelationId), payload, null, cancellationToken);
            return emitted.IsSuccess
                ? Result<ReplySent, IncomingRequestError>.Success(ReplySent.ToResultSink)
                : Result<ReplySent, IncomingRequestError>.Failure(new IncomingRequestError(IncomingRequestErrorCode.ResultRefused, emitted.Error.Message));
        }

        var delivered = await _broker.ReplyAsync(_stamp.ReplyTo, _stamp.CorrelationId, ReplyStatus.Ok, payload, _actor, cancellationToken);
        return Result<ReplySent, IncomingRequestError>.Success(delivered == ReplyDelivery.Appended ? ReplySent.Sent : ReplySent.InboxGone);
    }

    public void Dispose()
    {
        if (_disposed)
            return;
        _disposed = true;
        _broker.Cancellations.Unwatch(_stamp.CorrelationId);
    }
}
