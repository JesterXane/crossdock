using System.Globalization;
using System.Text;
using Crossdock.Kernel;
using Crossdock.Wire.Events;
using Crossdock.Wire.Requests;
using Crossdock.Wire;
using Crossdock.Eventing.Wire;
using Crossdock.Infrastructure.ChangeLog;

namespace Crossdock.Messaging.RequestReply;

/// <summary>A sent request's handle: its reply (decoded into <typeparamref name="TReply"/>, or a typed error) and its cancel.</summary>
internal sealed class PendingRequest<TReply> : IPendingRequest<TReply>
    where TReply : notnull, IWireMessage
{
    private readonly RequestReplyBroker _broker;
    private readonly RequesterInstance _instance;
    private readonly string _actor;

    public PendingRequest(RequestReplyBroker broker, RequesterInstance instance, RawPending raw, TimeSpan timeout, string actor)
    {
        _broker = broker;
        _instance = instance;
        _actor = actor;
        CorrelationId = raw.CorrelationId;
        Deadline = DateTimeOffset.FromUnixTimeMilliseconds(raw.DeadlineMs);
        Reply = MapAsync(raw, timeout);
    }

    public Guid CorrelationId { get; }

    public DateTimeOffset Deadline { get; }

    public Task<Result<TReply, RequestError>> Reply { get; }

    public Task<Result<bool, RequestError>> CancelAsync(CancellationToken cancellationToken = default) =>
        _broker.CancelAsync(_instance, CorrelationId, _actor, cancellationToken);

    private async Task<Result<TReply, RequestError>> MapAsync(RawPending raw, TimeSpan timeout)
    {
        var outcome = await raw.Outcome.ConfigureAwait(false);
        return RequestOutcomes.Map<TReply>(outcome, raw.CorrelationId, timeout);
    }
}

/// <summary>How the end of a wait becomes the caller's typed result.</summary>
internal static class RequestOutcomes
{
    public static Result<TReply, RequestError> Map<TReply>(ReplyWaitResult<ReplyRecord> outcome, Guid id, TimeSpan timeout)
        where TReply : notnull, IWireMessage
    {
        switch (outcome.End)
        {
            case ReplyWaitEnd.Replied when outcome.Reply is { Status: ReplyStatus.Ok } reply:
                var decoded = WireMessages.Decode<TReply>(reply.Value ?? []);
                return decoded.IsSuccess
                    ? Result<TReply, RequestError>.Success(decoded.Value)
                    : Fail<TReply>(RequestErrorCode.ReplyUndecodable, $"The reply is not a {TReply.WireName} v{TReply.WireVersion}: {decoded.Error.Code}: {decoded.Error.Message}", id);
            case ReplyWaitEnd.Replied:
                var reason = outcome.Reply?.Value is { } bytes ? Encoding.UTF8.GetString(bytes) : "";
                return Fail<TReply>(RequestErrorCode.DeadLettered, $"The responders gave up on the request; it is in a dead-letter queue. {reason}".TrimEnd(), id);
            case ReplyWaitEnd.TimedOut:
                return Fail<TReply>(RequestErrorCode.TimedOut, $"No reply within {timeout.ToString("c", CultureInfo.InvariantCulture)}.", id);
            case ReplyWaitEnd.Cancelled:
                return Fail<TReply>(RequestErrorCode.Cancelled, "The request was cancelled.", id);
            default:
                return Fail<TReply>(RequestErrorCode.Stopped, "The broker stopped (or the requester instance detached) while the caller waited.", id);
        }
    }

    private static Result<TReply, RequestError> Fail<TReply>(RequestErrorCode code, string message, Guid id) where TReply : notnull =>
        Result<TReply, RequestError>.Failure(new RequestError(code, message, id));
}

/// <summary>
/// The app's <see cref="IRequester"/> (scoped): it sends through this process's default requester instance, with the scope's
/// actor recorded on a cancel.
/// </summary>
internal sealed class Requester(RequestReplyBroker broker, IActorContext actor) : IRequester
{
    private string Actor => actor.Actor ?? throw new InvalidOperationException("A request needs an actor.");

    public async Task<Result<IPendingRequest<TReply>, RequestError>> SendAsync<TRequest, TReply>(
        RequestTarget target, TRequest request, TimeSpan timeout, SendOptions? options = null, CancellationToken cancellationToken = default)
        where TRequest : IRequest<TReply>
        where TReply : notnull, IWireMessage
    {
        var instance = await broker.DefaultInstanceAsync(cancellationToken);
        if (instance.IsFailure)
            return Result<IPendingRequest<TReply>, RequestError>.Failure(instance.Error);
        return await instance.Value.SendAsync<TRequest, TReply>(target, request, timeout, Actor, options, cancellationToken);
    }

    public async Task<Result<TReply, RequestError>> RequestAsync<TRequest, TReply>(
        RequestTarget target, TRequest request, TimeSpan timeout, SendOptions? options = null, CancellationToken cancellationToken = default)
        where TRequest : IRequest<TReply>
        where TReply : notnull, IWireMessage
    {
        // The send itself is not cancelled by the token: once it is sent, a cancelled token cancels the request (at once when
        // it was cancelled already), so the caller always gets a typed Cancelled result, never an exception.
        var sent = await SendAsync<TRequest, TReply>(target, request, timeout, options, CancellationToken.None);
        if (sent.IsFailure)
            return Result<TReply, RequestError>.Failure(sent.Error);
        var pending = sent.Value;
        await using var registration = cancellationToken.Register(() => _ = pending.CancelAsync(CancellationToken.None));
        return await pending.Reply;
    }
}
