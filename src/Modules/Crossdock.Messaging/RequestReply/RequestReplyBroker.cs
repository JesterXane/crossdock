using System.Collections.Concurrent;
using System.Globalization;
using System.Text;
using Crossdock.Kernel;
using Crossdock.Wire.Events;
using Crossdock.Wire.Requests;
using Crossdock.Wire;
using Crossdock.Eventing.Wire;
using Crossdock.Infrastructure.ChangeLog;
using Crossdock.Messaging.Broker;
using Crossdock.Messaging.Data;
using Crossdock.Messaging.Data.Entities;
using Crossdock.Messaging.Exchanges;
using Crossdock.Messaging.Groups.Offsets;
using Crossdock.Messaging.Groups.Priority;
using Crossdock.Messaging.Scheduling;
using Crossdock.Messaging.Storage;
using Crossdock.Messaging.Topics;
using Microsoft.EntityFrameworkCore;
using Microsoft.Extensions.DependencyInjection;
using Microsoft.Extensions.Logging;

namespace Crossdock.Messaging.RequestReply;

/// <summary>Where a reply went.</summary>
internal enum ReplyDelivery
{
    /// <summary>It was appended to its inbox (and handed to its waiting caller, or recorded as late, when the owner read it).</summary>
    Appended,

    /// <summary>Its inbox no longer exists (it expired): the reply was recorded as late, INBOX_EXPIRED, and not stored.</summary>
    InboxGone,
}

/// <summary>
/// Request/reply on the broker (MSG 8). A request is an ordinary message, published to any topic, queue or exchange with
/// three reserved headers (<see cref="RpcHeaders"/>) and a TTL equal to its timeout; its responders are ordinary consumer
/// groups. Each requester instance has a hidden, log-backed inbox (<c>__rpc.inbox.&lt;id&gt;</c>), named by every request it
/// sends as its reply-to; a reply is appended to that inbox, read by its owner only, and matched to the waiting caller by
/// correlation id (<see cref="PendingReplies{TReply}"/>). A caller's wait ends with its reply, at its deadline, or when it is
/// cancelled; a reply that comes after that is recorded and never delivered.
/// </summary>
/// <remarks>
/// <para>
/// <b>Cancel.</b> The caller's wait ends at once; the cancel is appended to the cancel log (<see cref="RequestCancellations"/>)
/// so a group skips the request if it was not delivered yet, and a responder holding it can see it is cancelled.
/// </para>
/// <para>
/// <b>Inbox lifecycle.</b> An inbox is created with its instance's first request and lives while the instance heartbeats
/// (any send, reply received or <see cref="Heartbeat"/>) or has a caller waiting. After the session timeout without either,
/// <see cref="TickAsync"/> deletes it; its unread replies are recorded as late (INBOX_EXPIRED). After a restart every inbox
/// is kept one more session timeout, unowned, for an instance with its id to attach again; then it expires the same way.
/// </para>
/// </remarks>
internal sealed partial class RequestReplyBroker : IAsyncDisposable
{
    /// <summary>The actor of the broker's own actions: inbox creation and deletion, timeouts, and the dead-letter reply.</summary>
    public const string Actor = "system";

    private readonly MessageBroker _topics;
    private readonly ExchangeBroker _exchanges;
    private readonly RequestCancellations _cancels;
    private readonly RequestReplyAudit _audit;
    private readonly OffsetsStore _offsets;
    private readonly IServiceScopeFactory _scopes;
    private readonly RequestReplyOptions _options;
    private readonly IRequestReplyProbe _probe;
    private readonly TimeProvider _time;
    private readonly ILogger<RequestReplyBroker> _logger;
    private readonly ConcurrentDictionary<string, RequesterInstance> _instances = new(StringComparer.Ordinal);
    private readonly ConcurrentDictionary<Guid, ReplyInbox> _inboxes = new();
    private readonly SemaphoreSlim _start = new(1, 1);
    private readonly SemaphoreSlim _lifecycle = new(1, 1);
    private readonly SemaphoreSlim _defaultGate = new(1, 1);
    private RequesterInstance? _default;
    private volatile bool _started;
    private bool _disposed;
    private long _sent;
    private long _replies;
    private long _late;
    private long _skipped;
    private long _deadLetterReplies;
    private long _expiredInboxes;

    public RequestReplyBroker(
        MessageBroker topics, ExchangeBroker exchanges, RequestCancellations cancels, RequestReplyAudit audit, OffsetsStore offsets, IServiceScopeFactory scopes,
        RequestReplyOptions options, IRequestReplyProbe probe, TimeProvider time, ILogger<RequestReplyBroker> logger)
    {
        _topics = topics;
        _exchanges = exchanges;
        _cancels = cancels;
        _audit = audit;
        _offsets = offsets;
        _scopes = scopes;
        _options = options;
        _probe = probe;
        _time = time;
        _logger = logger;
        DefaultInstanceId = options.InstanceId ?? "app-" + BrokerIds.New(time).ToString("N", CultureInfo.InvariantCulture);
    }

    public RequestReplyOptions Options => _options;

    public RequestCancellations Cancellations => _cancels;

    public RequestReplyAudit Audit => _audit;

    /// <summary>The id of this process's default requester instance (the one <see cref="IRequester"/> uses).</summary>
    public string DefaultInstanceId { get; }

    /// <summary>The live requester instances, by id.</summary>
    public IReadOnlyCollection<RequesterInstance> Instances => (IReadOnlyCollection<RequesterInstance>)_instances.Values;

    /// <summary>The inboxes that exist, owned or not.</summary>
    public IReadOnlyCollection<ReplyInbox> Inboxes => (IReadOnlyCollection<ReplyInbox>)_inboxes.Values;

    /// <summary>Requests published since startup.</summary>
    public long Sent => Interlocked.Read(ref _sent);

    /// <summary>Replies appended to an inbox since startup.</summary>
    public long Replies => Interlocked.Read(ref _replies);

    /// <summary>Replies recorded as late (they reached no caller) since startup.</summary>
    public long LateReplies => Interlocked.Read(ref _late);

    /// <summary>Cancelled requests that consumer groups skipped since startup.</summary>
    public long SkippedCancelled => Interlocked.Read(ref _skipped);

    /// <summary>Error replies the broker sent for dead-lettered requests since startup.</summary>
    public long DeadLetterReplies => Interlocked.Read(ref _deadLetterReplies);

    /// <summary>Inboxes deleted because they expired (or their instance detached) since startup.</summary>
    public long ExpiredInboxes => Interlocked.Read(ref _expiredInboxes);

    /// <summary>A new correlation id (UUIDv7 on the broker's clock).</summary>
    public Guid NewCorrelationId() => BrokerIds.New(_time);

    // ---- Startup ----

    /// <summary>
    /// Rebuilds the cancel set from the cancel log (and writes any CANCELLED audit row a crash lost), and loads the inboxes
    /// that exist: each is kept, unowned, one session timeout from now, and reads on from its read position in
    /// __consumer_offsets (type 5), so a reply read before the restart is not read again. A read position whose inbox is gone
    /// (a crash between deleting an inbox and its tombstone) is tombstoned. Runs once; every command waits for it.
    /// </summary>
    public async Task EnsureStartedAsync(CancellationToken cancellationToken = default)
    {
        if (_started)
            return;
        await _start.WaitAsync(cancellationToken);
        try
        {
            if (_started)
                return;
            await _exchanges.EnsureInitializedAsync(cancellationToken);
            var entries = await _cancels.EnsureStartedAsync(cancellationToken);
            if (entries.Count > 0)
            {
                await _audit.WriteNowAsync(
                    [.. entries.Select(e => new RequestEndRow(e.CorrelationId, RequestCodes.Cancelled, e.Actor, e.CancelledAtMs, e.InboxId, e.TargetKind, e.TargetId, e.TimeoutMs))],
                    cancellationToken);
            }

            List<ReplyInboxRow> rows;
            await using (var scope = _scopes.CreateAsyncScope())
                rows = await scope.ServiceProvider.GetRequiredService<MessagingDbContext>().ReplyInboxes.AsNoTracking().ToListAsync(cancellationToken);
            await _offsets.EnsureLoadedAsync(cancellationToken);
            var positions = _offsets.InboxReadPositions();
            var now = NowMs();
            foreach (var row in rows)
            {
                if (await _topics.GetTopicAsync(InboxNames.Topic(row.Id), cancellationToken) is not { } topic)
                    continue;
                var inbox = new ReplyInbox(row.Id, row.InstanceId, topic, now);
                foreach (var (_, partitionId, position) in positions.Where(p => p.InboxId == row.Id))
                    inbox.Reader.Seek(partitionId, position);
                _inboxes[row.Id] = inbox;
            }

            var stale = positions.Where(p => !_inboxes.ContainsKey(p.InboxId)).ToList();
            if (stale.Count > 0)
            {
                await _offsets.WriteAtomicallyAsync(
                    [.. stale.Select(p => new OffsetWrite(new OffsetKey(p.InboxId, p.PartitionId, OffsetRecord.InboxReadType), null, long.MaxValue))],
                    cancellationToken);
            }

            if (rows.Count > 0)
                LogInboxesKept(_logger, rows.Count, _options.InboxSessionTimeout.TotalMilliseconds);
            _started = true;
        }
        finally
        {
            _start.Release();
        }
    }

    // ---- Instances ----

    /// <summary>
    /// Attaches a requester instance. Refused with InboxInUse while a live instance has the id. An inbox left by an earlier
    /// run (kept after a restart) is adopted: its unread replies are read at once (with no caller waiting, they are unmatched).
    /// </summary>
    public async Task<Result<RequesterInstance, RequestError>> AttachAsync(string instanceId, CancellationToken cancellationToken = default)
    {
        if (!TopicNames.IsValid(instanceId) || TopicNames.IsReserved(instanceId) || instanceId.Length > RequestReplyOptions.MaxInstanceIdLength)
            throw new ArgumentException($"'{instanceId}' is not a valid instance id: use 1 to {RequestReplyOptions.MaxInstanceIdLength} characters from a-z, A-Z, 0-9, '.', '_' and '-', not starting with '__'.", nameof(instanceId));
        await EnsureStartedAsync(cancellationToken);
        RequesterInstance instance;
        ReplyInbox? adopted;
        await _lifecycle.WaitAsync(cancellationToken);
        try
        {
            ObjectDisposedException.ThrowIf(_disposed, this);
            if (_instances.TryGetValue(instanceId, out var live) && !live.IsExpired)
                return Result<RequesterInstance, RequestError>.Failure(new RequestError(RequestErrorCode.InboxInUse, $"Requester instance '{instanceId}' is attached already.", Guid.Empty));
            instance = new RequesterInstance(this, instanceId, _options.KeepEnded, _time);
            adopted = _inboxes.Values.FirstOrDefault(i => i.InstanceId == instanceId && i.Owner is null && !i.Deleted);
            if (adopted is not null)
            {
                adopted.Owner = instance;
                instance.Inbox = adopted;
            }

            _instances[instanceId] = instance;
        }
        finally
        {
            _lifecycle.Release();
        }

        LogAttached(_logger, instanceId, adopted?.Id);
        if (adopted is not null)
            await CommitReadAsync(adopted, Drain(adopted, expiring: false), cancellationToken);
        return Result<RequesterInstance, RequestError>.Success(instance);
    }

    /// <summary>This process's default requester instance, attached (again, after it expired) when needed.</summary>
    public async Task<Result<RequesterInstance, RequestError>> DefaultInstanceAsync(CancellationToken cancellationToken = default)
    {
        await _defaultGate.WaitAsync(cancellationToken);
        try
        {
            if (_default is { IsExpired: false } live)
                return Result<RequesterInstance, RequestError>.Success(live);
            var attached = await AttachAsync(DefaultInstanceId, cancellationToken);
            if (attached.IsSuccess)
                _default = attached.Value;
            return attached;
        }
        finally
        {
            _defaultGate.Release();
        }
    }

    public Result<bool, RequestError> Heartbeat(RequesterInstance instance)
    {
        if (instance.IsExpired)
            return Expired<bool>(instance, Guid.Empty);
        instance.Touch(NowMs());
        return Result<bool, RequestError>.Success(true);
    }

    // ---- Send ----

    public async Task<Result<IPendingRequest<TReply>, RequestError>> SendAsync<TRequest, TReply>(
        RequesterInstance instance, RequestTarget target, TRequest request, TimeSpan timeout, string actor, SendOptions? options, CancellationToken cancellationToken)
        where TRequest : IRequest<TReply>
        where TReply : notnull, IWireMessage
    {
        ArgumentNullException.ThrowIfNull(request);
        ArgumentException.ThrowIfNullOrEmpty(actor);
        var id = NewCorrelationId();
        var payload = WireMessages.Encode(request);
        var sent = await SendRawAsync(instance, id, target, payload, timeout, options?.Lane ?? RequestLane.Normal, cancellationToken);
        return sent.IsFailure
            ? Result<IPendingRequest<TReply>, RequestError>.Failure(sent.Error)
            : Result<IPendingRequest<TReply>, RequestError>.Success(new PendingRequest<TReply>(this, instance, sent.Value, timeout, actor));
    }

    /// <summary>
    /// Publishes a request whose payload is already encoded. The caller is registered before the publish (so even a reply
    /// faster than the publish's return finds it), and withdrawn if the publish fails.
    /// </summary>
    public async Task<Result<RawPending, RequestError>> SendRawAsync(
        RequesterInstance instance, Guid id, RequestTarget target, byte[] payload, TimeSpan timeout, RequestLane lane, CancellationToken cancellationToken)
    {
        ArgumentNullException.ThrowIfNull(target);
        ArgumentNullException.ThrowIfNull(payload);
        await EnsureStartedAsync(cancellationToken);
        if (instance.IsExpired)
            return Expired<RawPending>(instance, id);
        instance.Touch(NowMs());
        if (_options.TimeoutProblem(timeout) is { } problem)
            return Fail<RawPending>(RequestErrorCode.InvalidTimeout, problem, id);
        if (!Enum.IsDefined(lane))
            return Fail<RawPending>(RequestErrorCode.PublishFailed, $"{(int)lane} is not a lane.", id);

        TargetKind kind;
        Guid targetId;
        TopicLog? topicLog = null;
        string? exchange = null;
        var routingKey = "";
        switch (target)
        {
            case RequestTarget.Topic t:
                if (!TopicNames.IsValid(t.Name) || TopicNames.IsReserved(t.Name) || await _topics.GetTopicAsync(t.Name, cancellationToken) is not { } log)
                    return Fail<RawPending>(RequestErrorCode.TargetNotFound, $"No topic is named '{t.Name}'.", id);
                if (lane != RequestLane.Normal)
                    return Fail<RawPending>(RequestErrorCode.PublishFailed, "Lanes belong to queues: a request to a topic is always in the normal lane.", id);
                (kind, targetId, topicLog) = (TargetKind.Topic, log.Id, log);
                break;
            case RequestTarget.Queue q:
                await _exchanges.EnsureInitializedAsync(cancellationToken);
                if (_exchanges.FindQueue(q.Name) is not { } queue)
                    return Fail<RawPending>(RequestErrorCode.TargetNotFound, $"No queue is named '{q.Name}'.", id);
                (kind, targetId, exchange, routingKey) = (TargetKind.Queue, queue.Definition.Id, ExchangeNames.DefaultExchange, q.Name);
                break;
            case RequestTarget.Exchange x:
                if (x.Name == ExchangeNames.DefaultExchange || await _exchanges.GetStateAsync(x.Name, cancellationToken) is not { Definition: { } definition })
                    return Fail<RawPending>(RequestErrorCode.TargetNotFound, $"No exchange is named '{x.Name}' (send to a queue by the queue's name).", id);
                (kind, targetId, exchange, routingKey) = (TargetKind.Exchange, definition.Id, x.Name, x.RoutingKey);
                break;
            default:
                return Fail<RawPending>(RequestErrorCode.TargetNotFound, "A request needs a target.", id);
        }

        var (inbox, unavailable) = await EnsureInboxAsync(instance, cancellationToken);
        if (unavailable is not null)
            return Fail<RawPending>(RequestErrorCode.InboxUnavailable, unavailable, id);
        if (inbox is null)
            return Expired<RawPending>(instance, id);

        var now = NowMs();
        var timeoutMs = (long)timeout.TotalMilliseconds;
        var deadline = now + timeoutMs;
        Task<ReplyWaitResult<ReplyRecord>>? wait;
        try
        {
            wait = instance.Pending.Register(id, deadline);
        }
        catch (ObjectDisposedException)
        {
            return Expired<RawPending>(instance, id); // the instance expired while this send created its inbox
        }

        if (wait is null)
            throw new InvalidOperationException($"Correlation id {id} is already in use.");
        var sent = new SentRequest(id, now, deadline, timeoutMs, inbox.Id, kind, targetId);
        instance.Sent[id] = sent;
        try
        {
            var headers = RpcHeaders.ForRequest(id, inbox.Id);
            RequestError? failure = null;
            if (topicLog is not null)
            {
                var key = ((RequestTarget.Topic)target).Key;
                var published = await topicLog.PublishAsync([new AppendRecord(key, payload, null, headers)], cancellationToken, expiry: new ExpiryStamp(null, deadline));
                if (published.IsFailure)
                {
                    failure = new RequestError(
                        published.Error.Code == PublishErrorCode.TopicNotFound ? RequestErrorCode.TargetNotFound : RequestErrorCode.PublishFailed, published.Error.Message, id);
                }
            }
            else
            {
                var brokerHeaders = headers.Append(new RecordHeader(ReservedHeaders.ExpiresAt, ReservedHeaders.EncodeExpiry(deadline))).ToList();
                var routed = await _exchanges.PublishCoreAsync(
                    new PublishToExchange(exchange!, routingKey, new AppendRecord(null, payload), null, lane == RequestLane.Normal ? null : (PriorityLane)lane),
                    brokerHeaders, cancellationToken);
                if (routed.IsFailure)
                {
                    failure = new RequestError(
                        routed.Error.Code is ExchangeErrorCode.ExchangeNotFound or ExchangeErrorCode.QueueNotFound ? RequestErrorCode.TargetNotFound : RequestErrorCode.PublishFailed,
                        routed.Error.Message, id);
                }
            }

            if (failure is not null)
            {
                Withdraw(instance, id);
                return Result<RawPending, RequestError>.Failure(failure);
            }
        }
        catch
        {
            Withdraw(instance, id);
            throw;
        }

        Interlocked.Increment(ref _sent);
        return Result<RawPending, RequestError>.Success(new RawPending(id, deadline, WatchAsync(instance, wait, sent)));
    }

    private static void Withdraw(RequesterInstance instance, Guid id)
    {
        instance.Pending.Withdraw(id);
        instance.Sent.TryRemove(id, out _);
    }

    /// <summary>
    /// Follows a wait to its end: a timeout is recorded (TIMED_OUT, by the broker) before the caller sees it, so the row is
    /// queued by the time the caller's error returns. A cancel records its own row.
    /// </summary>
    private async Task<ReplyWaitResult<ReplyRecord>> WatchAsync(RequesterInstance instance, Task<ReplyWaitResult<ReplyRecord>> wait, SentRequest sent)
    {
        var result = await wait.ConfigureAwait(false);
        instance.Sent.TryRemove(sent.CorrelationId, out _);
        if (result.End == ReplyWaitEnd.TimedOut)
        {
            _audit.Enqueue(new RequestEndRow(sent.CorrelationId, RequestCodes.TimedOut, Actor, result.EndedAtMs, sent.InboxId, sent.TargetKind, sent.TargetId, sent.TimeoutMs));
            LogTimedOut(_logger, instance.InstanceId, sent.CorrelationId, sent.TimeoutMs);
        }

        return result;
    }

    /// <summary>
    /// Creates the instance's inbox with its first request: the hidden topic and its row, in one transaction. The inbox is
    /// null when the instance expired meanwhile; the problem is set (and nothing was sent) when the topic or its row could not
    /// be created.
    /// </summary>
    private async Task<(ReplyInbox? Inbox, string? Problem)> EnsureInboxAsync(RequesterInstance instance, CancellationToken cancellationToken)
    {
        if (instance.Inbox is { Deleted: false } existing)
            return (existing, null);
        await instance.InboxGate.WaitAsync(cancellationToken);
        try
        {
            if (instance.Inbox is { Deleted: false } created)
                return (created, null);
            if (instance.IsExpired)
                return (null, null);
            var id = BrokerIds.New(_time);
            var name = InboxNames.Topic(id);
            try
            {
                await using (var scope = _scopes.CreateAsyncScope())
                {
                    scope.ServiceProvider.GetRequiredService<ActorContext>().Set(Actor);
                    var staged = scope.ServiceProvider.GetRequiredService<TopicCommands>().Stage(new CreateTopic(name, _options.InboxConfig, 1, new PartitionBounds(1, 1)));
                    if (staged.IsFailure)
                        return (null, $"Creating reply inbox {name} failed: {staged.Error.Message}");
                    var db = scope.ServiceProvider.GetRequiredService<MessagingDbContext>();
                    db.ReplyInboxes.Add(new ReplyInboxRow { Id = id, TopicId = staged.Value.Id, InstanceId = instance.InstanceId, CreatedAt = _time.GetUtcNow().UtcDateTime });
                    await db.SaveChangesAsync(cancellationToken);
                }
            }
            catch (Exception e) when (e is DbUpdateException or IOException or InvalidOperationException)
            {
                LogInboxUnavailable(_logger, e, instance.InstanceId, name);
                return (null, $"Creating reply inbox {name} failed: {e.Message}");
            }

            if (await _topics.GetTopicAsync(name, cancellationToken) is not { } topic)
                return (null, $"Reply inbox {name} was not created.");
            var inbox = new ReplyInbox(id, instance.InstanceId, topic, NowMs()) { Owner = instance };
            _inboxes[id] = inbox;
            instance.Inbox = inbox;
            LogInboxCreated(_logger, instance.InstanceId, id);
            await _probe.ReachedAsync(IRequestReplyProbe.InboxCreated, cancellationToken);
            return (inbox, null);
        }
        finally
        {
            instance.InboxGate.Release();
        }
    }

    // ---- Cancel ----

    /// <summary>
    /// Cancels a waiting request: the caller's wait ends at once (Cancelled), then the cancel is appended to the cancel log
    /// (on disk), then its audit row is queued. False when the wait had already ended.
    /// </summary>
    public async Task<Result<bool, RequestError>> CancelAsync(RequesterInstance instance, Guid correlationId, string actor, CancellationToken cancellationToken = default)
    {
        ArgumentException.ThrowIfNullOrEmpty(actor);
        if (!instance.Sent.TryGetValue(correlationId, out var sent) || !instance.Pending.Cancel(correlationId))
            return Result<bool, RequestError>.Success(false);
        var now = NowMs();
        instance.Touch(now);
        await _cancels.CancelAsync(new CancelEntry(correlationId, sent.DeadlineMs, now, actor, sent.InboxId, sent.TargetKind, sent.TargetId, sent.TimeoutMs), cancellationToken);
        await _probe.ReachedAsync(IRequestReplyProbe.CancelLogged, cancellationToken);
        _audit.Enqueue(new RequestEndRow(correlationId, RequestCodes.Cancelled, actor, now, sent.InboxId, sent.TargetKind, sent.TargetId, sent.TimeoutMs));
        LogCancelled(_logger, instance.InstanceId, correlationId, actor);
        return Result<bool, RequestError>.Success(true);
    }

    /// <summary>True when the request was cancelled (until its deadline).</summary>
    public bool IsCancelled(Guid correlationId) => _cancels.IsCancelled(correlationId);

    /// <summary>A consumer group skipped a cancelled request instead of delivering it: recorded (one row per group position).</summary>
    public void Skipped(Guid groupId, Guid partitionId, long offset, Guid correlationId)
    {
        Interlocked.Increment(ref _skipped);
        _audit.Enqueue(new CancelledSkipRow(correlationId, groupId, partitionId, offset, NowMs()));
    }

    // ---- Replies ----

    /// <summary>
    /// Appends a reply to the inbox named by a request's reply-to, and hands it to the inbox's owner when it is attached in this
    /// process (matched by correlation id before this returns). A reply to an inbox that no longer exists is recorded as late
    /// (INBOX_EXPIRED) and not stored.
    /// </summary>
    public async Task<ReplyDelivery> ReplyAsync(Guid inboxId, Guid correlationId, ReplyStatus status, byte[] value, string repliedBy, CancellationToken cancellationToken = default)
    {
        ArgumentException.ThrowIfNullOrEmpty(repliedBy);
        await EnsureStartedAsync(cancellationToken);
        // An append counts as in flight until it ends, and deleting an inbox waits for those first: a reply is either read
        // by the inbox's final drain (and recorded) or refused here (and recorded), never lost between the two.
        if (_inboxes.TryGetValue(inboxId, out var inbox) && inbox.TryBeginAppend())
        {
            try
            {
                var published = await inbox.Topic.PublishAsync([new AppendRecord(RpcHeaders.EncodeGuid(correlationId), value, null, RpcHeaders.ForReply(correlationId, status, repliedBy))], cancellationToken);
                if (published.IsSuccess)
                {
                    Interlocked.Increment(ref _replies);
                    await _probe.ReachedAsync(IRequestReplyProbe.ReplyAppended, cancellationToken);
                    if (inbox.Owner is { IsExpired: false })
                        await CommitReadAsync(inbox, Drain(inbox, expiring: false), cancellationToken);
                    return ReplyDelivery.Appended;
                }

                if (published.Error.Code != PublishErrorCode.TopicNotFound)
                    throw new InvalidOperationException($"Appending a reply to inbox {inboxId} failed: {published.Error.Message}");
            }
            finally
            {
                inbox.EndAppend();
            }
        }

        RecordLate(new LateReplyRow(correlationId, RequestCodes.InboxExpired, NowMs(), inboxId, repliedBy, null));
        LogInboxGone(_logger, correlationId, inboxId);
        return ReplyDelivery.InboxGone;
    }

    /// <summary>
    /// A request was dead-lettered after its responders' most attempts (MSG 5): its caller gets a DeadLettered error reply at
    /// once instead of waiting for its timeout. Not for a request that expired (its caller timed out at the same instant).
    /// </summary>
    public async Task DeadLetteredAsync(LogRecord original, string reason, CancellationToken cancellationToken = default)
    {
        if (RpcHeaders.RequestOf(original.Headers) is not { } stamp)
            return;
        Interlocked.Increment(ref _deadLetterReplies);
        await ReplyAsync(stamp.ReplyTo, stamp.CorrelationId, ReplyStatus.DeadLettered, Encoding.UTF8.GetBytes(reason), Actor, cancellationToken);
    }

    /// <summary>
    /// Reads an inbox's unread replies (only for its owner, or when it expires) and hands each to its waiting caller; one that
    /// reaches no caller is recorded as late, with its position in the inbox. At expiry every unread reply is INBOX_EXPIRED.
    /// Returns the inbox's read position after the read (its partition and the next offset to read), or null when nothing
    /// was read.
    /// </summary>
    private (Guid PartitionId, long Position)? Drain(ReplyInbox inbox, bool expiring)
    {
        lock (inbox.ReadLock)
        {
            if (inbox.Deleted)
                return null;
            var read = false;
            while (true)
            {
                var records = inbox.Reader.Poll();
                if (records.Count == 0)
                {
                    if (!read)
                        return null;
                    var (partitionId, position) = inbox.Reader.Positions.Single();
                    return (partitionId, position);
                }

                read = true;
                var now = NowMs();
                foreach (var (partitionId, record) in records)
                {
                    if (RpcHeaders.ReplyOf(record.Headers) is not { } stamp)
                    {
                        LogNotAReply(_logger, inbox.Id, record.Offset);
                        continue;
                    }

                    var reason = RequestCodes.InboxExpired;
                    if (!expiring && inbox.Owner is { } owner)
                    {
                        var match = owner.Pending.Complete(stamp.CorrelationId, new ReplyRecord(stamp.Status, record.Value, stamp.RepliedBy));
                        if (match == ReplyMatch.Delivered)
                        {
                            owner.Touch(now);
                            continue;
                        }

                        reason = match switch
                        {
                            ReplyMatch.LateAfterTimeout => RequestCodes.TimedOut,
                            ReplyMatch.LateAfterCancel => RequestCodes.Cancelled,
                            ReplyMatch.Duplicate => RequestCodes.Duplicate,
                            _ => RequestCodes.Unmatched,
                        };
                    }

                    RecordLate(new LateReplyRow(stamp.CorrelationId, reason, now, inbox.Id, stamp.RepliedBy, (partitionId, record.Offset)));
                }
            }
        }
    }

    /// <summary>
    /// Stores an inbox's read position (type 5 in __consumer_offsets) after a read, and returns once it is appended: a reply
    /// handed to its caller before a restart is then not read again (and recorded as late) after it. The position is the
    /// record's version, so a commit that loses a race with a later one is skipped.
    /// </summary>
    private async Task CommitReadAsync(ReplyInbox inbox, (Guid PartitionId, long Position)? read, CancellationToken cancellationToken)
    {
        if (read is not { } r)
            return;
        await _offsets.WriteAsync(new OffsetKey(inbox.Id, r.PartitionId, OffsetRecord.InboxReadType), new OffsetSnapshot(r.Position, NowMs(), []), r.Position, cancellationToken);
    }

    private void RecordLate(LateReplyRow row)
    {
        Interlocked.Increment(ref _late);
        _audit.Enqueue(row);
        LogLate(_logger, row.CorrelationId, row.ReasonCode, row.InboxId);
    }

    // ---- Maintenance ----

    /// <summary>
    /// One maintenance pass: an instance with a caller waiting is alive; one silent for the session timeout expires (its inbox
    /// is deleted), and so does an unowned inbox (after a restart) that nobody attached to within the session timeout.
    /// </summary>
    public async Task TickAsync(CancellationToken cancellationToken = default)
    {
        await EnsureStartedAsync(cancellationToken);
        var now = NowMs();
        var session = (long)_options.InboxSessionTimeout.TotalMilliseconds;
        foreach (var instance in _instances.Values)
        {
            if (instance.IsExpired)
                continue;
            if (instance.Waiting > 0)
            {
                instance.Touch(now);
                continue;
            }

            if (now - instance.LastHeartbeatMs >= session)
                await ExpireAsync(instance, graceful: false, cancellationToken);
        }

        foreach (var inbox in _inboxes.Values)
        {
            if (inbox.Owner is null && !inbox.Deleted && now - inbox.OrphanHeartbeatMs >= session)
                await ExpireOrphanAsync(inbox, cancellationToken);
        }
    }

    /// <summary>
    /// Deletes an inbox kept after a restart that no instance attached to within the session timeout. Checked again under
    /// the lifecycle lock, so an inbox an instance adopted meanwhile is kept.
    /// </summary>
    internal async Task<bool> ExpireOrphanAsync(ReplyInbox inbox, CancellationToken cancellationToken = default)
    {
        await _lifecycle.WaitAsync(cancellationToken);
        try
        {
            var session = (long)_options.InboxSessionTimeout.TotalMilliseconds;
            if (inbox.Owner is not null || inbox.Deleted || NowMs() - inbox.OrphanHeartbeatMs < session)
                return false;
            LogOrphanExpired(_logger, inbox.Id, inbox.InstanceId);
            await DeleteInboxAsync(inbox, cancellationToken);
            return true;
        }
        finally
        {
            _lifecycle.Release();
        }
    }

    /// <summary>
    /// Ends an instance: its waiting callers end (Stopped), its id is free, and its inbox is deleted. Not graceful (no
    /// heartbeat): checked again under the lifecycle lock, so an instance that heartbeat or got a waiting caller meanwhile is
    /// kept. Returns whether it ended.
    /// </summary>
    public async Task<bool> ExpireAsync(RequesterInstance instance, bool graceful, CancellationToken cancellationToken = default)
    {
        await _lifecycle.WaitAsync(cancellationToken);
        try
        {
            if (instance.IsExpired)
                return false;
            if (!graceful && (instance.Waiting > 0 || NowMs() - instance.LastHeartbeatMs < (long)_options.InboxSessionTimeout.TotalMilliseconds))
                return false;
            instance.MarkExpired();
            _instances.TryRemove(new KeyValuePair<string, RequesterInstance>(instance.InstanceId, instance));
        }
        finally
        {
            _lifecycle.Release();
        }

        instance.Pending.Dispose();
        LogExpired(_logger, instance.InstanceId, graceful ? "detached" : "no heartbeat within the session timeout");
        await instance.InboxGate.WaitAsync(cancellationToken);
        try
        {
            if (instance.Inbox is { } inbox)
                await DeleteInboxAsync(inbox, cancellationToken);
        }
        finally
        {
            instance.InboxGate.Release();
        }

        return true;
    }

    /// <summary>
    /// Closes the inbox to new replies and waits for the appends in flight, records its unread replies as late
    /// (INBOX_EXPIRED), deletes its topic and row in one transaction, then tombstones its read position (type 5).
    /// </summary>
    private async Task DeleteInboxAsync(ReplyInbox inbox, CancellationToken cancellationToken)
    {
        await inbox.CloseAsync().WaitAsync(cancellationToken);
        Drain(inbox, expiring: true);
        await _probe.ReachedAsync(IRequestReplyProbe.InboxDrained, cancellationToken);
        lock (inbox.ReadLock)
        {
            if (inbox.Deleted)
                return;
            inbox.Deleted = true;
        }

        _inboxes.TryRemove(inbox.Id, out _);
        var topic = inbox.Topic;
        using (await topic.LockStructureAsync(cancellationToken))
        {
            if (!topic.IsClosed)
            {
                await using var scope = _scopes.CreateAsyncScope();
                scope.ServiceProvider.GetRequiredService<ActorContext>().Set(Actor);
                var db = scope.ServiceProvider.GetRequiredService<MessagingDbContext>();
                db.ReplyInboxes.RemoveRange(await db.ReplyInboxes.Where(r => r.Id == inbox.Id).ToListAsync(cancellationToken));
                await scope.ServiceProvider.GetRequiredService<TopicCommands>().StageDeleteAsync(topic.Id, cancellationToken);
                await db.SaveChangesAsync(cancellationToken);
                _topics.Remove(topic);
            }
        }

        foreach (var key in topic.Layout.Partitions.Select(p => new OffsetKey(inbox.Id, p.Id, OffsetRecord.InboxReadType)))
        {
            if (_offsets.Get(key) is not null || _offsets.VersionOf(key) > 0)
                await _offsets.WriteAsync(key, null, long.MaxValue, cancellationToken); // an inbox never read has no position to remove
        }
        Interlocked.Increment(ref _expiredInboxes);
        LogInboxDeleted(_logger, inbox.Id, inbox.InstanceId);
    }

    private long NowMs() => _time.GetUtcNow().ToUnixTimeMilliseconds();

    private static Result<T, RequestError> Fail<T>(RequestErrorCode code, string message, Guid id) where T : notnull =>
        Result<T, RequestError>.Failure(new RequestError(code, message, id));

    private static Result<T, RequestError> Expired<T>(RequesterInstance instance, Guid id) where T : notnull =>
        Fail<T>(RequestErrorCode.InboxExpired, $"Requester instance '{instance.InstanceId}' expired (no heartbeat within the session timeout, or it detached): attach again.", id);

    /// <summary>Ends every waiting caller (Stopped). Inboxes are kept: after a restart they wait one session timeout for their instance.</summary>
    public async ValueTask DisposeAsync()
    {
        await _lifecycle.WaitAsync();
        try
        {
            _disposed = true;
        }
        finally
        {
            _lifecycle.Release();
        }

        foreach (var instance in _instances.Values)
            instance.Pending.Dispose();
    }

    [LoggerMessage(Level = LogLevel.Information, Message = "Kept {Count} reply inboxes from before the restart; each expires {SessionMs} ms from now unless its instance attaches again.")]
    private static partial void LogInboxesKept(ILogger logger, int count, double sessionMs);

    [LoggerMessage(Level = LogLevel.Information, Message = "Requester instance {Instance} attached (adopted inbox: {InboxId}).")]
    private static partial void LogAttached(ILogger logger, string instance, Guid? inboxId);

    [LoggerMessage(Level = LogLevel.Warning, Message = "Requester instance {Instance} could not create its reply inbox {Topic}; the send was refused with InboxUnavailable.")]
    private static partial void LogInboxUnavailable(ILogger logger, Exception exception, string instance, string topic);

    [LoggerMessage(Level = LogLevel.Information, Message = "Requester instance {Instance} created its reply inbox {InboxId}.")]
    private static partial void LogInboxCreated(ILogger logger, string instance, Guid inboxId);

    [LoggerMessage(Level = LogLevel.Information, Message = "Request {CorrelationId} of instance {Instance} timed out after {TimeoutMs} ms.")]
    private static partial void LogTimedOut(ILogger logger, string instance, Guid correlationId, long timeoutMs);

    [LoggerMessage(Level = LogLevel.Information, Message = "Request {CorrelationId} of instance {Instance} was cancelled by {Actor}.")]
    private static partial void LogCancelled(ILogger logger, string instance, Guid correlationId, string actor);

    [LoggerMessage(Level = LogLevel.Information, Message = "The reply to request {CorrelationId} reached no caller ({Reason}, inbox {InboxId}); it was recorded, not delivered.")]
    private static partial void LogLate(ILogger logger, Guid correlationId, string reason, Guid inboxId);

    [LoggerMessage(Level = LogLevel.Information, Message = "The reply to request {CorrelationId} was addressed to inbox {InboxId}, which no longer exists.")]
    private static partial void LogInboxGone(ILogger logger, Guid correlationId, Guid inboxId);

    [LoggerMessage(Level = LogLevel.Warning, Message = "Inbox {InboxId} holds a record at offset {Offset} that is not a reply; it was skipped.")]
    private static partial void LogNotAReply(ILogger logger, Guid inboxId, long offset);

    [LoggerMessage(Level = LogLevel.Information, Message = "Requester instance {Instance} expired ({How}).")]
    private static partial void LogExpired(ILogger logger, string instance, string how);

    [LoggerMessage(Level = LogLevel.Information, Message = "Inbox {InboxId} of instance {Instance} was not attached to within the session timeout after the restart; it expires.")]
    private static partial void LogOrphanExpired(ILogger logger, Guid inboxId, string instance);

    [LoggerMessage(Level = LogLevel.Information, Message = "Deleted inbox {InboxId} of instance {Instance}.")]
    private static partial void LogInboxDeleted(ILogger logger, Guid inboxId, string instance);
}
