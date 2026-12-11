using System.Collections.Concurrent;
using Crossdock.Kernel;
using Crossdock.Wire.Events;
using Crossdock.Wire.Requests;
using Crossdock.Wire;
using Crossdock.Messaging.Scheduling;

namespace Crossdock.Messaging.RequestReply;

/// <summary>A request this instance sent and is waiting on: what its audit row needs if it ends without a reply.</summary>
internal sealed record SentRequest(Guid CorrelationId, long SentAtMs, long DeadlineMs, long TimeoutMs, Guid InboxId, TargetKind TargetKind, Guid TargetId);

/// <summary>A request sent through the raw API: its id, its deadline, and how its wait ends.</summary>
internal sealed record RawPending(Guid CorrelationId, long DeadlineMs, Task<ReplyWaitResult<ReplyRecord>> Outcome);

/// <summary>
/// A requester instance (MSG 8): one logical app instance that sends requests and receives their replies in its own inbox.
/// Until separate app instances exist (MSG 12 and 19), several instances can run in one process, each with its own id. It
/// is created by <see cref="RequestReplyBroker.AttachAsync"/>; its inbox is created with its first request. Every send, every
/// reply it receives and every <see cref="Heartbeat"/> keeps it alive, and so does any caller still waiting; after the
/// session timeout without either it expires: its inbox is deleted, and it refuses new requests with InboxExpired.
/// Thread-safe.
/// </summary>
internal sealed class RequesterInstance
{
    private readonly RequestReplyBroker _broker;
    private long _lastHeartbeatMs;
    private volatile bool _expired;

    internal RequesterInstance(RequestReplyBroker broker, string instanceId, TimeSpan keepEnded, TimeProvider time)
    {
        _broker = broker;
        InstanceId = instanceId;
        Pending = new PendingReplies<ReplyRecord>(time, keepEnded);
        _lastHeartbeatMs = time.GetUtcNow().ToUnixTimeMilliseconds();
    }

    public string InstanceId { get; }

    /// <summary>The callers waiting for replies, by correlation id.</summary>
    internal PendingReplies<ReplyRecord> Pending { get; }

    /// <summary>The requests waiting for a reply (removed when their wait ends).</summary>
    internal ConcurrentDictionary<Guid, SentRequest> Sent { get; } = new();

    /// <summary>The instance's inbox; null until its first request.</summary>
    public ReplyInbox? Inbox { get; internal set; }

    /// <summary>Serializes the creation of the inbox.</summary>
    internal SemaphoreSlim InboxGate { get; } = new(1, 1);

    public bool IsExpired => _expired;

    public long LastHeartbeatMs => Interlocked.Read(ref _lastHeartbeatMs);

    /// <summary>How many callers wait for a reply.</summary>
    public int Waiting => Pending.Waiting;

    /// <summary>Counts of this instance's waits: replies delivered, timeouts, cancels, late, duplicate and unmatched replies.</summary>
    public ReplyCounts Counts => Pending.Counts;

    internal void Touch(long nowMs) => Interlocked.Exchange(ref _lastHeartbeatMs, nowMs);

    internal void MarkExpired() => _expired = true;

    /// <summary>A heartbeat: keeps the instance (and its inbox) alive. Fails when it has expired.</summary>
    public Result<bool, RequestError> Heartbeat() => _broker.Heartbeat(this);

    /// <summary>Sends <paramref name="request"/> and returns its handle at once (see <see cref="IRequester.SendAsync{TRequest, TReply}"/>).</summary>
    public Task<Result<IPendingRequest<TReply>, RequestError>> SendAsync<TRequest, TReply>(
        RequestTarget target, TRequest request, TimeSpan timeout, string actor, SendOptions? options = null, CancellationToken cancellationToken = default)
        where TRequest : IRequest<TReply>
        where TReply : notnull, IWireMessage =>
        _broker.SendAsync<TRequest, TReply>(this, target, request, timeout, actor, options, cancellationToken);

    /// <summary>Sends already-encoded bytes as a request (the codec is the caller's): the raw path the typed one is built on.</summary>
    public Task<Result<RawPending, RequestError>> SendRawAsync(
        RequestTarget target, byte[] payload, TimeSpan timeout, RequestLane lane = RequestLane.Normal, CancellationToken cancellationToken = default) =>
        _broker.SendRawAsync(this, BrokerCorrelation(), target, payload, timeout, lane, cancellationToken);

    /// <summary>Cancels a waiting request (see <see cref="IPendingRequest{TReply}.CancelAsync"/>); <paramref name="actor"/> is recorded.</summary>
    public Task<Result<bool, RequestError>> CancelAsync(Guid correlationId, string actor, CancellationToken cancellationToken = default) =>
        _broker.CancelAsync(this, correlationId, actor, cancellationToken);

    /// <summary>
    /// Leaves gracefully: every waiting caller ends with Stopped, the inbox is deleted (unread replies are recorded as late,
    /// INBOX_EXPIRED) and the instance id is free again.
    /// </summary>
    public Task DetachAsync(CancellationToken cancellationToken = default) => _broker.ExpireAsync(this, graceful: true, cancellationToken);

    private Guid BrokerCorrelation() => _broker.NewCorrelationId();
}
