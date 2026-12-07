using System.Collections.Concurrent;
using System.Text;
using Crossdock.Contracts;
using Crossdock.Infrastructure.ChangeLog;
using Crossdock.Messaging.Broker;
using Crossdock.Messaging.Exchanges.Routing;
using Crossdock.Messaging.Exchanges.StoreOnce;
using Crossdock.Messaging.Groups.Priority;
using Crossdock.Messaging.Scheduling;
using Crossdock.Messaging.Storage;
using Crossdock.Messaging.Topics;
using Microsoft.Extensions.DependencyInjection;
using Microsoft.Extensions.Logging;

namespace Crossdock.Messaging.Exchanges;

/// <summary>A queue as the broker runs it: its definition, its open topic and (MSG 7) its lane cycle when it has lanes.</summary>
internal sealed record QueueState(QueueDefinition Definition, TopicLog Topic)
{
    public LaneCycle? Lanes { get; } = Definition.Lanes is { } weights ? new LaneCycle(weights) : null;
}

/// <summary>An exchange as the broker routes it: its definition (null for the default exchange), alternate and router.</summary>
internal sealed record ExchangeState(ExchangeDefinition? Definition, Guid? AlternateId, ExchangeRouter? Router)
{
    public bool IsDefault => Definition is null;

    public string Name => Definition?.Name ?? ExchangeNames.DefaultExchange;

    public string TopicName => ExchangeNames.ExchangeTopic(Name);
}

/// <summary>A message read from a queue: where its pointer is, and the message it points at with its routing key.</summary>
internal sealed record QueueMessage(Guid PartitionId, long Offset, string RoutingKey, ExchangePosition? Source, LogRecord Message);

/// <summary>What one retention-hold pass did.</summary>
internal sealed record HoldReport(int SegmentsDeleted, IReadOnlyDictionary<Guid, long> Holds);

/// <summary>What recovery found in one exchange log partition: the pointers it had to write again.</summary>
internal sealed record DeliveryRecovery(Guid PartitionId, long CheckedOffset, int PointersRewritten);

/// <summary>
/// Routes and stores messages published to exchanges, once. Internal to the module; no Contracts type and no HTTP.
/// </summary>
/// <remarks>
/// <para>
/// <b>Store once.</b> A routed message is appended once to its exchange's log (an internal MSG 2 topic, routed by the hash of
/// the routing key), in one batch with its routing key and a manifest of the queues it goes to. That append is the commit
/// point. Then each queue gets a 25-byte pointer record (exchange log partition and offset). Deliveries from one exchange log
/// partition are serialized (<see cref="PartitionHandle.Delivery"/>): a batch's pointers are all written before the next
/// batch. So after a crash only the last batch of each partition can be missing pointers, and recovery writes them.
/// </para>
/// <para>
/// <b>Retention hold.</b> An exchange log has no retention of its own. A segment is deleted once it is below every pointer the
/// queues still keep and below every delivery still in progress; the queues' own retention decides when pointers go.
/// </para>
/// </remarks>
internal sealed partial class ExchangeBroker(
    MessageBroker topics, IServiceScopeFactory scopes, TimeProvider time, ILogger<ExchangeBroker> logger) : IDisposable
{
    /// <summary>The actor recorded in the change log for the broker's own metadata changes.</summary>
    public const string Actor = "system:messaging-broker";

    private readonly SemaphoreSlim _metadata = new(1, 1);
    private readonly SemaphoreSlim _initializing = new(1, 1);
    private readonly Lock _holdLock = new();
    private readonly ConcurrentDictionary<Guid, ExchangeState> _states = new();
    private readonly ConcurrentDictionary<string, Guid> _stateIds = new(StringComparer.Ordinal);
    private readonly ConcurrentDictionary<Guid, QueueState> _queues = new();
    private readonly ConcurrentDictionary<string, Guid> _queueIds = new(StringComparer.Ordinal);
    private readonly ConcurrentDictionary<string, TopicLog> _exchangeLogs = new(StringComparer.Ordinal);
    private readonly ConcurrentDictionary<Guid, TopicLog> _partitionOwners = new();
    private readonly ConcurrentDictionary<string, byte> _draining = new(StringComparer.Ordinal);
    private readonly Dictionary<Guid, PointerTracker> _trackers = [];
    private readonly Dictionary<Guid, long> _checkpointed = [];
    private readonly List<DeliveryRecovery> _recoveries = [];
    private Dictionary<Guid, long> _lastLowest = [];
    private long _version;
    private volatile bool _initialized;

    public MessageBroker Topics => topics;

    public bool IsInitialized => _initialized;

    /// <summary>What recovery did when the broker started (one entry per exchange log partition it checked).</summary>
    public IReadOnlyList<DeliveryRecovery> Recoveries
    {
        get
        {
            lock (_recoveries)
                return [.. _recoveries];
        }
    }

    /// <summary>The queues open right now.</summary>
    public IReadOnlyCollection<QueueState> Queues => (IReadOnlyCollection<QueueState>)_queues.Values;

    /// <summary>The exchange logs open right now (the default exchange's and deleted exchanges' still-referenced logs included).</summary>
    public IReadOnlyCollection<TopicLog> ExchangeLogs => (IReadOnlyCollection<TopicLog>)_exchangeLogs.Values;

    /// <summary>The logs of deleted exchanges that queue pointers still reference.</summary>
    public IReadOnlyCollection<string> DrainingLogs => (IReadOnlyCollection<string>)_draining.Keys;

    // ---- Startup and recovery ----

    /// <summary>
    /// Opens every queue and exchange log and recovers interrupted deliveries, once. Every publish, read and command waits
    /// for it, so nothing sees a delivery a crash left half done.
    /// </summary>
    public async Task EnsureInitializedAsync(CancellationToken cancellationToken = default)
    {
        if (_initialized)
            return;
        await _initializing.WaitAsync(cancellationToken);
        try
        {
            if (_initialized)
                return;
            await using var scope = scopes.CreateAsyncScope();
            var registry = scope.ServiceProvider.GetRequiredService<ExchangeRegistry>();

            foreach (var name in await registry.TopicNamesWithPrefixAsync(ExchangeNames.QueueTopicPrefix, cancellationToken))
            {
                var topic = await topics.GetTopicAsync(name, cancellationToken);
                if (topic is not null && await registry.FindQueueByTopicAsync(topic.Id, cancellationToken) is { } queue)
                    AddQueue(queue, topic);
            }

            foreach (var name in await registry.TopicNamesWithPrefixAsync(ExchangeNames.ExchangeTopicPrefix, cancellationToken))
            {
                var topic = await topics.GetTopicAsync(name, cancellationToken);
                if (topic is null)
                    continue;
                AddExchangeLog(topic);
                if (name != ExchangeNames.ExchangeTopic(ExchangeNames.DefaultExchange)
                    && await registry.FindExchangeByTopicAsync(topic.Id, cancellationToken) is null)
                    _draining.TryAdd(name, 0);
            }

            foreach (var log in _exchangeLogs.Values)
            {
                foreach (var handle in log.Handles)
                {
                    await handle.Delivery.WaitAsync(cancellationToken);
                    try
                    {
                        var recovery = await RecoverPartitionAsync(handle);
                        if (recovery is not null)
                        {
                            lock (_recoveries)
                                _recoveries.Add(recovery);
                        }
                    }
                    finally
                    {
                        handle.Delivery.Release();
                    }
                }
            }

            _initialized = true;
        }
        finally
        {
            _initializing.Release();
        }
    }

    /// <summary>
    /// Makes sure every queue named in the last batch of the partition has its pointer, then marks every delivery below the
    /// log end complete and writes the checkpoint. Called with the partition's delivery lock held. Returns null when the
    /// partition has no open log.
    /// </summary>
    private async Task<DeliveryRecovery?> RecoverPartitionAsync(PartitionHandle handle)
    {
        var log = handle.Log;
        if (log is null)
            return null;

        var end = log.LogEndOffset;
        var from = Math.Max(DeliveryCheckpoint.Read(handle.Directory) ?? log.LogStartOffset, log.LogStartOffset);
        var rewritten = 0;
        if (from < end && FindLastDelivery(log, from, end) is { } last)
        {
            var position = new ExchangePosition(handle.Id, last.Message.Offset);
            foreach (var queueId in DeliveryBatch.DecodeManifest(last.Manifest.Value))
            {
                if (!_queues.TryGetValue(queueId, out var queue) || HasPointer(queue.Topic, position))
                    continue;
                var result = await queue.Topic.PublishAsync(
                    [Pointer(queue, position, last.Message, last.Message.Timestamp)], CancellationToken.None, RecordBatch.PointerBatch, PointerExpiry(last.Message));
                if (result.IsSuccess)
                {
                    rewritten++;
                    LogPointerRewritten(logger, queue.Definition.Name, handle.Id, position.Offset);
                }
            }
        }

        handle.DeliveredEnd = end;
        handle.DeliveryInDoubt = false;
        DeliveryCheckpoint.Write(handle.Directory, end);
        lock (_checkpointed)
            _checkpointed[handle.Id] = end;
        return new DeliveryRecovery(handle.Id, from, rewritten);
    }

    private sealed record LastDelivery(LogRecord Message, LogRecord Manifest);

    /// <summary>
    /// The last delivery batch (message, routing key, manifest) at or after <paramref name="from"/>. Every delivery batch has
    /// exactly three records, so the last one starts three offsets before the end; if those records are not a delivery batch,
    /// the log is read from <paramref name="from"/>.
    /// </summary>
    private static LastDelivery? FindLastDelivery(PartitionLog log, long from, long end)
    {
        if (end - 3 >= from && Records(log, end - 3, end) is [{ IsReserved: false } message, { Attributes: RecordAttributes.RoutingKey }, { Attributes: RecordAttributes.Manifest } manifest]
            && message.Offset == end - 3)
            return new LastDelivery(message, manifest);

        LastDelivery? last = null;
        LogRecord? pending = null;
        foreach (var record in Records(log, from, end))
        {
            if (!record.IsReserved)
                pending = record;
            else if (record.Attributes == RecordAttributes.Manifest && pending is not null)
                last = new LastDelivery(pending, record);
        }

        return last;
    }

    /// <summary>The records from <paramref name="from"/> up to <paramref name="end"/>.</summary>
    private static List<LogRecord> Records(PartitionLog log, long from, long end)
    {
        var records = new List<LogRecord>();
        var offset = from;
        while (offset < end)
        {
            var read = log.Read(offset);
            if (read.IsFailure)
                break;
            records.AddRange(read.Value.Records.Where(r => r.Offset >= from && r.Offset < end));
            if (read.Value.NextOffset <= offset)
                break;
            offset = read.Value.NextOffset;
        }

        return records;
    }

    /// <summary>
    /// Whether the queue holds the pointer to <paramref name="position"/>. Each partition is read backwards, segment by
    /// segment, until a pointer into the same exchange partition shows up: pointers from one exchange partition are in
    /// offset order, so the newest one tells whether this one was written.
    /// </summary>
    private static bool HasPointer(TopicLog queue, ExchangePosition position)
    {
        foreach (var handle in queue.Handles)
        {
            if (handle.Log is not { } log)
                continue;
            var segments = log.Segments;
            for (var i = segments.Count - 1; i >= 0; i--)
            {
                var segmentEnd = i + 1 < segments.Count ? segments[i + 1].BaseOffset : log.LogEndOffset;
                var newest = -1L;
                foreach (var record in Records(log, segments[i].BaseOffset, segmentEnd))
                {
                    if (!record.IsPointer || record.Value is null)
                        continue;
                    var pointer = PointerRecord.Decode(record.Value);
                    if (pointer.PartitionId == position.PartitionId)
                        newest = Math.Max(newest, pointer.Offset);
                }

                if (newest >= position.Offset)
                    return true;
                if (newest >= 0)
                    break; // this partition's newest pointer from that exchange partition is older
            }
        }

        return false;
    }

    private void AddQueue(QueueDefinition queue, TopicLog topic)
    {
        _queues[queue.Id] = new QueueState(queue, topic);
        _queueIds[queue.Name] = queue.Id;
    }

    private void AddExchangeLog(TopicLog topic)
    {
        _exchangeLogs[topic.Name] = topic;
        foreach (var handle in topic.Handles)
            _partitionOwners[handle.Id] = topic;
    }

    // ---- Metadata (called by ExchangeCommands) ----

    /// <summary>The binding lock: serializes declarations, deletions, binds and unbinds.</summary>
    public async Task<IDisposable> LockMetadataAsync(CancellationToken cancellationToken = default)
    {
        await _metadata.WaitAsync(cancellationToken);
        return new Releaser(_metadata);
    }

    /// <summary>Forgets every compiled exchange: the next publish loads the bindings as they are now.</summary>
    public void Invalidate()
    {
        Interlocked.Increment(ref _version);
        _states.Clear();
        _stateIds.Clear();
    }

    public void QueueDeclared(QueueDefinition queue, TopicLog topic)
    {
        AddQueue(queue, topic);
        Invalidate();
    }

    public void QueueDeleted(QueueDefinition queue)
    {
        _queues.TryRemove(queue.Id, out _);
        _queueIds.TryRemove(new KeyValuePair<string, Guid>(queue.Name, queue.Id));
        Invalidate();
    }

    public void ExchangeDeclared(TopicLog log)
    {
        AddExchangeLog(log);
        _draining.TryRemove(log.Name, out _);
        Invalidate();
    }

    public void ExchangeDeleted(string name)
    {
        var topicName = ExchangeNames.ExchangeTopic(name);
        if (_exchangeLogs.ContainsKey(topicName))
            _draining.TryAdd(topicName, 0);
        Invalidate();
    }

    public QueueState? FindQueue(string name) => _queueIds.TryGetValue(name, out var id) ? _queues.GetValueOrDefault(id) : null;

    /// <summary>MSG 7: the open queue with this id, or null.</summary>
    public QueueState? FindQueue(Guid id) => _queues.GetValueOrDefault(id);

    /// <summary>MSG 7: the exchange with this id and its current bindings (a scheduled message's target), or null.</summary>
    internal Task<ExchangeState?> FindStateAsync(Guid id, CancellationToken cancellationToken = default) => GetStateAsync(id, cancellationToken);

    /// <summary>MSG 7: the exchange's log (where a released message's marker is looked for), opened or created.</summary>
    internal Task<TopicLog> LogOfAsync(ExchangeState state, CancellationToken cancellationToken = default) => ExchangeLogAsync(state, cancellationToken);

    // ---- Routing ----

    /// <summary>The exchange named <paramref name="name"/> with its current bindings; null when there is none.</summary>
    public async Task<ExchangeState?> GetStateAsync(string name, CancellationToken cancellationToken = default)
    {
        if (name == ExchangeNames.DefaultExchange)
            return DefaultState;
        if (_stateIds.TryGetValue(name, out var id) && _states.TryGetValue(id, out var cached))
            return cached;

        var version = Interlocked.Read(ref _version);
        await using var scope = scopes.CreateAsyncScope();
        var registry = scope.ServiceProvider.GetRequiredService<ExchangeRegistry>();
        var definition = await registry.FindExchangeAsync(name, cancellationToken);
        return definition is null ? null : await LoadStateAsync(registry, definition.Id, version, cancellationToken);
    }

    private async Task<ExchangeState?> GetStateAsync(Guid id, CancellationToken cancellationToken)
    {
        if (_states.TryGetValue(id, out var cached))
            return cached;
        var version = Interlocked.Read(ref _version);
        await using var scope = scopes.CreateAsyncScope();
        return await LoadStateAsync(scope.ServiceProvider.GetRequiredService<ExchangeRegistry>(), id, version, cancellationToken);
    }

    private async Task<ExchangeState?> LoadStateAsync(ExchangeRegistry registry, Guid id, long version, CancellationToken cancellationToken)
    {
        var snapshot = await registry.LoadSnapshotAsync(id, cancellationToken);
        if (snapshot is null)
            return null;
        var state = new ExchangeState(snapshot.Definition, snapshot.AlternateId, ExchangeRouter.Create(snapshot.Definition.Type, snapshot.Routes));
        if (Interlocked.Read(ref _version) == version)
        {
            _states[id] = state;
            _stateIds[state.Name] = id;
        }

        return state;
    }

    private static readonly ExchangeState DefaultState = new(null, null, null);

    /// <summary>
    /// The queues a message reaches from <paramref name="entry"/>, following exchange-to-exchange bindings. An exchange is
    /// visited at most once, so a cycle (which binding refuses anyway) cannot loop. Each queue appears once.
    /// </summary>
    public async Task<List<Guid>> ResolveAsync(ExchangeState entry, string routingKey, IReadOnlyList<RecordHeader> headers, CancellationToken cancellationToken = default)
    {
        var queues = new List<Guid>();
        var seenQueues = new HashSet<Guid>();
        var visited = new HashSet<Guid>();
        var pending = new Queue<ExchangeState>();
        pending.Enqueue(entry);
        if (entry.Definition is { } first)
            visited.Add(first.Id);

        while (pending.TryDequeue(out var state))
        {
            if (state.IsDefault)
            {
                if (_queueIds.TryGetValue(routingKey, out var id) && seenQueues.Add(id))
                    queues.Add(id);
                continue;
            }

            var destinations = new HashSet<Destination>();
            state.Router!.Route(routingKey, headers, destinations);
            foreach (var destination in destinations)
            {
                if (!destination.IsExchange)
                {
                    if (seenQueues.Add(destination.Id))
                        queues.Add(destination.Id);
                }
                else if (visited.Add(destination.Id) && await GetStateAsync(destination.Id, cancellationToken) is { } next)
                {
                    pending.Enqueue(next);
                }
            }
        }

        return queues;
    }

    // ---- Publish ----

    /// <summary>
    /// Routes the message, stores it once in the exchange's log and writes one pointer per queue it reaches. A message no
    /// queue matches goes to the alternate exchange; if there is none or it cannot route the message either, the publish
    /// returns <see cref="ExchangeErrorCode.Unroutable"/> and nothing is stored. Nothing is dropped without an error.
    /// </summary>
    /// <remarks>
    /// MSG 7: a producer's headers may not use the broker's reserved prefixes. The message's TTL is stamped on the stored
    /// message as its absolute expiry (now + TTL), and its lane as <c>__lane</c>; each pointer carries the lane (in a queue
    /// with lanes) and the expiry the queue's topic stamps: the shorter of the message's and the queue's.
    /// </remarks>
    public async Task<Result<Routed, ExchangeError>> PublishAsync(PublishToExchange command, CancellationToken cancellationToken = default)
    {
        if (ReservedHeaders.FirstForbidden(command.Message.Headers) is { } reserved)
            return Fail(ExchangeErrorCode.ReservedHeader, ReservedHeaders.ForbiddenMessage(reserved));
        return await PublishCoreAsync(command, null, cancellationToken);
    }

    /// <summary>
    /// Publishes as <see cref="PublishAsync"/>, for the broker itself: <paramref name="brokerHeaders"/> (a scheduled message's
    /// release marker) are added to the stored message.
    /// </summary>
    internal async Task<Result<Routed, ExchangeError>> PublishCoreAsync(
        PublishToExchange command, IReadOnlyList<RecordHeader>? brokerHeaders, CancellationToken cancellationToken = default)
    {
        await EnsureInitializedAsync(cancellationToken);
        var message = command.Message;
        if (message.Value is null)
            return Fail(ExchangeErrorCode.Empty, "A message needs a value.");
        if (command.Ttl is { } ttl && TopicCommands.TtlProblem(ttl) is { } ttlProblem)
            return Fail(ExchangeErrorCode.InvalidTtl, ttlProblem);

        var entry = await GetStateAsync(command.Exchange, cancellationToken);
        if (entry is null)
            return Fail(ExchangeErrorCode.ExchangeNotFound, $"No exchange is named '{command.Exchange}'.");

        var headers = message.Headers ?? [];
        var queueIds = await ResolveAsync(entry, command.RoutingKey, headers, cancellationToken);
        var viaAlternate = false;
        if (queueIds.Count == 0 && entry.AlternateId is { } alternateId && await GetStateAsync(alternateId, cancellationToken) is { } alternate)
        {
            queueIds = await ResolveAsync(alternate, command.RoutingKey, headers, cancellationToken);
            viaAlternate = queueIds.Count > 0;
        }

        var targets = queueIds.Select(id => _queues.GetValueOrDefault(id)).OfType<QueueState>().ToList();
        if (targets.Count == 0)
        {
            var alternateText = entry.AlternateId is null ? "it has no alternate exchange" : "its alternate exchange could not route it either";
            return Fail(ExchangeErrorCode.Unroutable,
                $"No queue matched the message published to {Describe(entry)} with routing key '{command.RoutingKey}', and {alternateText}. Nothing was stored.");
        }

        var now = time.GetUtcNow().ToUnixTimeMilliseconds();
        var timestamp = message.Timestamp ?? now;
        var stampHeaders = new List<RecordHeader>();
        if (brokerHeaders is not null)
            stampHeaders.AddRange(brokerHeaders);
        long? messageExpiry = command.Ttl is { } messageTtl ? TimeToLive.ExpiresAt(now, TopicCommands.ToMs(messageTtl), null) : null;
        if (messageExpiry is { } expires)
            stampHeaders.Add(new RecordHeader(ReservedHeaders.ExpiresAt, ReservedHeaders.EncodeExpiry(expires)));
        if (command.Lane is { } lane)
            stampHeaders.Add(new RecordHeader(ReservedHeaders.Lane, ReservedHeaders.EncodeLane(lane)));
        if (stampHeaders.Count > 0)
            message = message with { Headers = ReservedHeaders.With(message.Headers, [.. stampHeaders]) };
        foreach (var target in targets)
        {
            var pointerBytes = PointerRecord.BatchSize(message.Key, timestamp);
            if (pointerBytes > target.Topic.Definition.Config.SegmentBytes)
                return Fail(ExchangeErrorCode.RecordTooLarge, $"The message's pointer is {pointerBytes} bytes as a batch; a segment of queue '{target.Definition.Name}' holds {target.Topic.Definition.Config.SegmentBytes}.");
        }

        var log = await ExchangeLogAsync(entry, cancellationToken);
        var records = DeliveryBatch.Build(message, timestamp, command.RoutingKey, [.. targets.Select(t => t.Definition.Id)]);
        var appended = await log.AppendLockedAsync(
            KeyHash.Of(Encoding.UTF8.GetBytes(command.RoutingKey)), records, RecoverIfInDoubtAsync, cancellationToken);
        if (appended.IsFailure)
        {
            return appended.Error.Code == PublishErrorCode.RecordTooLarge
                ? Fail(ExchangeErrorCode.RecordTooLarge, $"The message, its routing key and its manifest do not fit a segment of the log of {Describe(entry)}: {appended.Error.Message}")
                : Fail(ExchangeErrorCode.ExchangeNotFound, $"The log of {Describe(entry)} was deleted.");
        }

        var (handle, append) = appended.Value;
        _partitionOwners[handle.Id] = log;
        var position = new ExchangePosition(handle.Id, append.BaseOffset);
        try
        {
            // The batch is stored: from here on every pointer must be written, so the publish is no longer cancellable.
            var routed = new List<RoutedQueue>(targets.Count);
            foreach (var target in targets)
            {
                var result = await target.Topic.PublishAsync(
                    [Pointer(target, position, message, timestamp)], CancellationToken.None, RecordBatch.PointerBatch, PointerExpiry(message));
                if (result.IsSuccess)
                    routed.Add(new RoutedQueue(target.Definition.Name, result.Value.Positions[0].PartitionId, result.Value.Positions[0].Offset));
                else if (result.Error.Code != PublishErrorCode.TopicNotFound) // a queue deleted meanwhile needs no pointer
                    throw new InvalidOperationException($"Writing the pointer to queue '{target.Definition.Name}' failed: {result.Error.Message}");
            }

            handle.DeliveredEnd = append.LastOffset + 1;
            return Result<Routed, ExchangeError>.Success(new Routed(entry.Name, handle.Id, position.Offset, routed, viaAlternate));
        }
        catch
        {
            handle.DeliveryInDoubt = true; // the next delivery from this partition writes the missing pointers first
            throw;
        }
        finally
        {
            handle.Delivery.Release();
        }
    }

    /// <summary>
    /// MSG 7: a message's pointer in a queue. In a queue with lanes it carries the message's lane (high or low; normal is
    /// the default and is left out); a queue without lanes ignores the lane. MSG 8: a request's pointer carries its
    /// <c>__rpc.correlation-id</c>.
    /// </summary>
    private static AppendRecord Pointer(QueueState queue, ExchangePosition position, LogRecord message, long timestamp) =>
        Pointer(queue, position, new AppendRecord(message.Key, message.Value, message.Timestamp, message.Headers), timestamp);

    private static AppendRecord Pointer(QueueState queue, ExchangePosition position, AppendRecord message, long timestamp)
    {
        var lane = ReservedHeaders.LaneOf(message.Headers ?? []);
        List<RecordHeader>? headers = null;
        if (queue.Lanes is not null && lane != PriorityLane.Normal)
            (headers ??= []).Add(new RecordHeader(ReservedHeaders.Lane, ReservedHeaders.EncodeLane(lane)));

        // MSG 8: a request's pointer carries its correlation id, so a group can skip a cancelled request without resolving it.
        if (RequestReply.RpcHeaders.CorrelationOf(message.Headers) is { } request)
            (headers ??= []).Add(new RecordHeader(RequestReply.RpcHeaders.CorrelationId, RequestReply.RpcHeaders.EncodeGuid(request)));
        return PointerRecord.For(position, message.Key, timestamp, headers);
    }

    /// <summary>MSG 7: a pointer expires at the queue's TTL from now, capped by the message's own expiry (the shorter wins).</summary>
    private static ExpiryStamp PointerExpiry(AppendRecord message) => new(null, ReservedHeaders.ExpiryOf(message.Headers ?? []));

    private static ExpiryStamp PointerExpiry(LogRecord message) => new(null, ReservedHeaders.ExpiryOf(message.Headers));

    private async Task RecoverIfInDoubtAsync(PartitionHandle handle)
    {
        if (handle.DeliveryInDoubt)
            await RecoverPartitionAsync(handle);
    }

    private static string Describe(ExchangeState state) => state.IsDefault ? "the default exchange" : $"exchange '{state.Name}'";

    /// <summary>The open log of the exchange; the default exchange's log is created the first time it is needed.</summary>
    private async Task<TopicLog> ExchangeLogAsync(ExchangeState state, CancellationToken cancellationToken)
    {
        var name = state.TopicName;
        if (_exchangeLogs.TryGetValue(name, out var open) && !open.IsClosed)
            return open;
        var topic = await topics.GetTopicAsync(name, cancellationToken);
        if (topic is null && state.IsDefault)
            topic = await CreateDefaultLogAsync(cancellationToken);
        if (topic is null)
            throw new InvalidOperationException($"The log of {Describe(state)} ({name}) does not exist.");
        AddExchangeLog(topic);
        return topic;
    }

    private async Task<TopicLog> CreateDefaultLogAsync(CancellationToken cancellationToken)
    {
        using (await LockMetadataAsync(cancellationToken))
        {
            var name = ExchangeNames.ExchangeTopic(ExchangeNames.DefaultExchange);
            if (await topics.GetTopicAsync(name, cancellationToken) is { } existing)
                return existing;
            await using var scope = scopes.CreateAsyncScope();
            scope.ServiceProvider.GetRequiredService<ActorContext>().Set(Actor);
            var staged = scope.ServiceProvider.GetRequiredService<TopicCommands>().Stage(new CreateTopic(name, ExchangeLogConfig(LogConfig.Default)));
            if (staged.IsFailure)
                throw new InvalidOperationException(staged.Error.Message);
            await scope.ServiceProvider.GetRequiredService<Data.MessagingDbContext>().SaveChangesAsync(cancellationToken);
            return await topics.GetTopicAsync(name, cancellationToken) ?? throw new InvalidOperationException($"Topic {name} was not created.");
        }
    }

    /// <summary>An exchange log keeps its segments until the retention hold releases them: no age or size retention of its own.</summary>
    public static LogConfig ExchangeLogConfig(LogConfig config) => config with { RetentionMs = long.MaxValue, RetentionBytes = null };

    private static Result<Routed, ExchangeError> Fail(ExchangeErrorCode code, string message) =>
        Result<Routed, ExchangeError>.Failure(new ExchangeError(code, message));

    // ---- Reading queues ----

    /// <summary>A reader of the queue's messages (pointers resolved) whose key hashes fall in <paramref name="range"/>.</summary>
    public async Task<QueueReader?> OpenQueueReaderAsync(string queue, HashRange? range = null, CancellationToken cancellationToken = default)
    {
        await EnsureInitializedAsync(cancellationToken);
        return FindQueue(queue) is { } state ? new QueueReader(this, new TopicReader(state.Topic, range ?? HashRange.Full)) : null;
    }

    /// <summary>
    /// The message a pointer points at, with its routing key (the next record of the same batch). Throws when the exchange
    /// log no longer has it, which the retention hold rules out.
    /// </summary>
    public (LogRecord Message, string RoutingKey) Resolve(ExchangePosition position)
    {
        var log = ExchangePartitionLog(position.PartitionId)
            ?? throw new InvalidOperationException($"No open exchange log has partition {position.PartitionId}.");
        var read = log.Read(position.Offset, maxBytes: 1);
        if (read.IsFailure)
            throw new InvalidOperationException($"Exchange log partition {position.PartitionId} no longer has offset {position.Offset}: {read.Error.Message}");

        LogRecord? message = null;
        var routingKey = "";
        foreach (var record in read.Value.Records)
        {
            if (record.Offset == position.Offset)
                message = record;
            else if (record.Offset == position.Offset + 1 && record.Attributes == RecordAttributes.RoutingKey)
                routingKey = DeliveryBatch.DecodeRoutingKey(record.Value);
        }

        return (message ?? throw new InvalidOperationException($"Exchange log partition {position.PartitionId} has no record at offset {position.Offset}."), routingKey);
    }

    private PartitionLog? ExchangePartitionLog(Guid partitionId)
    {
        if (_partitionOwners.TryGetValue(partitionId, out var owner) && owner.Handle(partitionId)?.Log is { } log)
            return log;
        foreach (var topic in _exchangeLogs.Values)
        {
            if (topic.Handle(partitionId) is { Log: { } found })
            {
                _partitionOwners[partitionId] = topic;
                return found;
            }
        }

        return null;
    }

    // ---- Retention hold ----

    /// <summary>
    /// One retention-hold pass. For each exchange log partition, the hold is the lowest of: the offset below which every
    /// delivery is complete, and the lowest offset any queue's retained pointers reference. Closed segments wholly below the
    /// hold are deleted. Then each partition's delivered offset is checkpointed. Run after the queues' own retention, so
    /// pointers that expired no longer hold anything.
    /// </summary>
    public HoldReport ApplyRetentionHolds()
    {
        if (!_initialized)
            return new HoldReport(0, new Dictionary<Guid, long>());

        lock (_holdLock)
        {
            // 1. Delivery frontiers first: a delivery that finishes after this read is held by its frontier anyway.
            var frontiers = new Dictionary<Guid, (PartitionHandle Handle, PartitionLog Log, long Frontier)>();
            foreach (var topic in _exchangeLogs.Values)
            {
                foreach (var handle in topic.Handles)
                {
                    if (handle.Log is not { } log)
                        continue;
                    var delivered = handle.DeliveredEnd;
                    frontiers[handle.Id] = (handle, log, delivered < 0 ? log.LogStartOffset : delivered);
                }
            }

            // 2. What the queues' retained pointers reference.
            var lowest = new Dictionary<Guid, long>();
            var live = new HashSet<Guid>();
            foreach (var queue in _queues.Values)
            {
                foreach (var handle in queue.Topic.Handles)
                {
                    if (handle.Log is not { } log)
                        continue;
                    live.Add(handle.Id);
                    if (!_trackers.TryGetValue(handle.Id, out var tracker))
                        _trackers[handle.Id] = tracker = new PointerTracker();
                    try
                    {
                        tracker.Update(log);
                    }
                    catch (ObjectDisposedException)
                    {
                        continue; // retired or deleted meanwhile: it holds nothing
                    }

                    tracker.CollectLowest(lowest);
                }
            }

            foreach (var gone in _trackers.Keys.Where(id => !live.Contains(id)).ToList())
                _trackers.Remove(gone);

            // 3. Delete below the hold, then checkpoint.
            var holds = new Dictionary<Guid, long>();
            var deleted = 0;
            foreach (var (id, (handle, log, frontier)) in frontiers)
            {
                var hold = lowest.TryGetValue(id, out var referenced) ? Math.Min(frontier, referenced) : frontier;
                holds[id] = hold;
                try
                {
                    deleted += log.ApplyHold(hold);
                    CheckpointIfMoved(handle, frontier);
                }
                catch (ObjectDisposedException)
                {
                    // the exchange log was deleted meanwhile
                }
            }

            _lastLowest = lowest;
            return new HoldReport(deleted, holds);
        }
    }

    private void CheckpointIfMoved(PartitionHandle handle, long frontier)
    {
        if (handle.DeliveredEnd < 0)
            return;
        lock (_checkpointed)
        {
            if (_checkpointed.TryGetValue(handle.Id, out var written) && written == frontier)
                return;
            _checkpointed[handle.Id] = frontier;
        }

        DeliveryCheckpoint.Write(handle.Directory, frontier);
    }

    /// <summary>
    /// Deletes the logs of deleted exchanges that no queue pointer references any more (as of the last hold pass) and that
    /// have no delivery in progress. A log whose exchange was declared again is kept. Returns the logs deleted.
    /// </summary>
    public async Task<IReadOnlyList<string>> DeleteDrainedExchangeLogsAsync(CancellationToken cancellationToken = default)
    {
        var deleted = new List<string>();
        if (!_initialized || _draining.IsEmpty)
            return deleted;

        using (await LockMetadataAsync(cancellationToken))
        {
            Dictionary<Guid, long> lowest;
            lock (_holdLock)
                lowest = _lastLowest;
            foreach (var name in _draining.Keys.ToList())
            {
                if (!_exchangeLogs.TryGetValue(name, out var topic))
                {
                    _draining.TryRemove(name, out _);
                    continue;
                }

                var referenced = topic.Handles.Any(h => lowest.ContainsKey(h.Id)
                    || (h.Log is { } log && h.DeliveredEnd < log.LogEndOffset));
                if (referenced)
                    continue;

                await using var scope = scopes.CreateAsyncScope();
                scope.ServiceProvider.GetRequiredService<ActorContext>().Set(Actor);
                var result = await scope.ServiceProvider.GetRequiredService<TopicCommands>().DeleteAsync(name, cancellationToken);
                _exchangeLogs.TryRemove(name, out _);
                _draining.TryRemove(name, out _);
                foreach (var handle in topic.Handles)
                    _partitionOwners.TryRemove(handle.Id, out _);
                if (result.IsSuccess)
                {
                    deleted.Add(name);
                    LogDrainedLogDeleted(logger, name);
                }
            }
        }

        return deleted;
    }

    public void Dispose()
    {
        // Write each exchange partition's checkpoint at shutdown, so the next start has nothing to check.
        foreach (var topic in _exchangeLogs.Values)
        {
            foreach (var handle in topic.Handles)
            {
                if (handle.Log is null || handle.DeliveredEnd < 0 || handle.DeliveryInDoubt || !handle.Delivery.Wait(0))
                    continue;
                try
                {
                    CheckpointIfMoved(handle, handle.DeliveredEnd);
                }
                catch (Exception e) when (e is IOException or UnauthorizedAccessException)
                {
                    // the next start reads from the last checkpoint instead
                }
                finally
                {
                    handle.Delivery.Release();
                }
            }
        }
    }

    [LoggerMessage(Level = LogLevel.Warning, Message = "Recovery wrote the missing pointer of exchange log partition {PartitionId} offset {Offset} to queue {Queue}: a crash interrupted that delivery.")]
    private static partial void LogPointerRewritten(ILogger logger, string queue, Guid partitionId, long offset);

    [LoggerMessage(Level = LogLevel.Information, Message = "Deleted the log {Topic} of a deleted exchange: no queue pointer references it any more.")]
    private static partial void LogDrainedLogDeleted(ILogger logger, string topic);

    private sealed class Releaser(SemaphoreSlim semaphore) : IDisposable
    {
        private int _released;

        public void Dispose()
        {
            if (Interlocked.Exchange(ref _released, 1) == 0)
                semaphore.Release();
        }
    }
}
