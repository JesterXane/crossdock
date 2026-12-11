using System.Collections.Concurrent;
using Crossdock.Kernel;
using Crossdock.Wire.Events;
using Crossdock.Wire.Requests;
using Crossdock.Infrastructure.ChangeLog;
using Crossdock.Infrastructure.Wire;
using Crossdock.Messaging.Exchanges;
using Crossdock.Messaging.Groups;
using Crossdock.Messaging.Groups.DeadLetters;
using Crossdock.Messaging.Groups.Retries;
using Crossdock.Messaging.Storage;
using Crossdock.Messaging.Topics;
using Microsoft.Extensions.DependencyInjection;

namespace Crossdock.Messaging.Events;

/// <summary>
/// MSG 9: the broker side of the outbox and inbox (the Contracts <see cref="IEventPublisher"/> and
/// <see cref="IEventSubscriber"/>). Topology: one direct exchange per producing module, <c>&lt;module&gt;.events</c>; the routing
/// key is the event's wire name and the record key the aggregate id (16 bytes, big-endian), so MSG 4 keeps one aggregate's
/// events in order. Each handler has its own queue and consumer group, <c>&lt;consumer module&gt;.&lt;handler&gt;</c>, bound to each
/// event it reads, with the MSG 5 retry policy and dead-letter queue. Exchanges, queues, bindings and groups are declared
/// idempotently, as the broker's actor.
/// </summary>
internal sealed class EventBus(IServiceScopeFactory scopes, ExchangeBroker exchanges, GroupCoordinator coordinator, DeadLetterQueues deadLetters) : IEventPublisher, IEventSubscriber
{
    public const string ExchangeSuffix = ".events";

    private readonly ConcurrentDictionary<string, bool> _declared = new(StringComparer.Ordinal);

    public static string ExchangeOf(string module) => module + ExchangeSuffix;

    public static string QueueOf(string consumerModule, string handlerName) => consumerModule + "." + handlerName;

    // ---- Publish ----

    public async Task<Result<EventPublished, EventPublishError>> PublishAsync(OutgoingEvent @event, CancellationToken cancellationToken = default)
    {
        ArgumentNullException.ThrowIfNull(@event);
        if (WireSchema.NameProblem(@event.SourceModule) is { } moduleProblem)
            return PublishFailed(EventPublishErrorCode.Invalid, $"The module name is not valid: {moduleProblem}");
        if (WireSchema.NameProblem(@event.EventName) is { } nameProblem)
            return PublishFailed(EventPublishErrorCode.Invalid, $"The event name is not valid: {nameProblem}");
        if (@event.Payload is not { Length: > 0 })
            return PublishFailed(EventPublishErrorCode.Invalid, "An event needs a payload.");

        var exchange = ExchangeOf(@event.SourceModule);
        if (await EnsureExchangeAsync(exchange, cancellationToken) is { } declareError)
            return PublishFailed(EventPublishErrorCode.Refused, declareError);

        var message = new AppendRecord(EventHeaders.EncodeGuid(@event.AggregateId), @event.Payload, null, null);
        var routed = await exchanges.PublishCoreAsync(new PublishToExchange(exchange, @event.EventName, message), EventHeaders.For(@event), cancellationToken);
        if (routed.IsSuccess)
            return Result<EventPublished, EventPublishError>.Success(new EventPublished(@event.MessageId, routed.Value.Queues.Count));

        switch (routed.Error.Code)
        {
            case ExchangeErrorCode.Unroutable:
                return PublishFailed(EventPublishErrorCode.NoRoute, $"No handler's queue is bound to '{@event.EventName}' on exchange '{exchange}'.");
            case ExchangeErrorCode.ExchangeNotFound:
                _declared.TryRemove(exchange, out _); // deleted meanwhile: declared again on the next publish
                return PublishFailed(EventPublishErrorCode.Unavailable, routed.Error.Message);
            default:
                return PublishFailed(EventPublishErrorCode.Refused, $"{routed.Error.Code}: {routed.Error.Message}");
        }
    }

    // ---- Subscribe ----

    public async Task<Result<IEventSubscription, EventSubscribeError>> SubscribeAsync(EventSubscription subscription, CancellationToken cancellationToken = default)
    {
        ArgumentNullException.ThrowIfNull(subscription);
        if (Problem(subscription) is { } problem)
            return SubscribeFailed(EventSubscribeErrorCode.Invalid, problem);

        var queue = QueueOf(subscription.ConsumerModule, subscription.HandlerName);
        await using (var scope = scopes.CreateAsyncScope())
        {
            scope.ServiceProvider.GetRequiredService<ActorContext>().Set(ExchangeBroker.Actor);
            var exchangeCommands = scope.ServiceProvider.GetRequiredService<ExchangeCommands>();
            var groupCommands = scope.ServiceProvider.GetRequiredService<GroupCommands>();

            // The MSG 2/3 default partitions with auto-scaling on (the MSG 2 settings): the record key is the aggregate id, so a
            // split spreads aggregates over partitions, and so over the handler's instances, while each aggregate stays in order.
            var declared = await exchangeCommands.HandleAsync(new DeclareQueue(queue, Autoscale: AutoscaleSettings.Default), cancellationToken);
            if (declared.IsFailure)
                return SubscribeFailed(EventSubscribeErrorCode.Refused, $"Queue '{queue}': {declared.Error.Message}");

            foreach (var source in subscription.Sources)
            {
                var exchange = ExchangeOf(source.Module);
                if (await EnsureExchangeAsync(exchange, cancellationToken) is { } declareError)
                    return SubscribeFailed(EventSubscribeErrorCode.Refused, declareError);
                foreach (var name in source.EventNames)
                {
                    var bound = await exchangeCommands.HandleAsync(new Bind(exchange, new BindingDestination.ToQueue(queue), new BindingRule.RoutingKey(name)), cancellationToken);
                    if (bound.IsFailure && bound.Error.Code != ExchangeErrorCode.BindingExists)
                        return SubscribeFailed(EventSubscribeErrorCode.Refused, $"Binding '{name}' from '{exchange}' to '{queue}': {bound.Error.Message}");
                }
            }

            var created = await groupCommands.HandleAsync(new CreateGroup(queue), cancellationToken);
            if (created.IsFailure && created.Error.Code != GroupErrorCode.GroupExists)
                return SubscribeFailed(EventSubscribeErrorCode.Refused, $"Group '{queue}': {created.Error.Message}");
            var target = new SubscriptionTarget.Queue(queue);
            var subscribed = await groupCommands.HandleAsync(new Subscribe(queue, target), cancellationToken);
            if (subscribed.IsFailure && subscribed.Error.Code != GroupErrorCode.AlreadySubscribed)
                return SubscribeFailed(EventSubscribeErrorCode.Refused, $"Group '{queue}' reading queue '{queue}': {subscribed.Error.Message}");
            var policy = await groupCommands.HandleAsync(new SetRetryPolicy(queue, target, RetryPolicy.Default with { MaxAttempts = subscription.MaxAttempts }), cancellationToken);
            if (policy.IsFailure)
                return SubscribeFailed(EventSubscribeErrorCode.Refused, $"Retry policy of '{queue}': {policy.Error.Message}");
        }

        var joined = await coordinator.JoinAsync(queue, cancellationToken: cancellationToken);
        return joined.IsSuccess
            ? Result<IEventSubscription, EventSubscribeError>.Success(new EventBusSubscription(joined.Value, queue, exchanges, deadLetters))
            : SubscribeFailed(EventSubscribeErrorCode.Refused, joined.Error.Message);
    }

    private static string? Problem(EventSubscription subscription)
    {
        if (WireSchema.NameProblem(subscription.ConsumerModule) is { } module)
            return $"The consumer module name is not valid: {module}";
        if (WireSchema.NameProblem(subscription.HandlerName) is { } handler)
            return $"The handler name is not valid: {handler}";
        if (subscription.MaxAttempts is < 1 or > RetryPolicy.MaxMaxAttempts)
            return $"The most attempts must be from 1 to {RetryPolicy.MaxMaxAttempts}.";
        if (subscription.Sources is not { Count: > 0 } || subscription.Sources.Any(s => s.EventNames is not { Count: > 0 }))
            return "A subscription reads at least one event of at least one module.";
        foreach (var source in subscription.Sources)
        {
            if (WireSchema.NameProblem(source.Module) is { } sourceProblem)
                return $"The source module name is not valid: {sourceProblem}";
            if (source.EventNames.Select(WireSchema.NameProblem).FirstOrDefault(p => p is not null) is { } eventProblem)
                return $"An event name is not valid: {eventProblem}";
        }

        return null;
    }

    /// <summary>Declares the module's exchange once per process (idempotent); the error text when it cannot be.</summary>
    private async Task<string?> EnsureExchangeAsync(string exchange, CancellationToken cancellationToken)
    {
        if (_declared.ContainsKey(exchange))
            return null;
        await using var scope = scopes.CreateAsyncScope();
        scope.ServiceProvider.GetRequiredService<ActorContext>().Set(ExchangeBroker.Actor);
        var declared = await scope.ServiceProvider.GetRequiredService<ExchangeCommands>().HandleAsync(new DeclareExchange(exchange, ExchangeType.Direct), cancellationToken);
        if (declared.IsFailure)
            return $"Exchange '{exchange}': {declared.Error.Message}";
        _declared[exchange] = true;
        return null;
    }

    private static Result<EventPublished, EventPublishError> PublishFailed(EventPublishErrorCode code, string message) =>
        Result<EventPublished, EventPublishError>.Failure(new EventPublishError(code, message));

    private static Result<IEventSubscription, EventSubscribeError> SubscribeFailed(EventSubscribeErrorCode code, string message) =>
        Result<IEventSubscription, EventSubscribeError>.Failure(new EventSubscribeError(code, message));
}

/// <summary>A handler's live subscription: one member of its consumer group. Disposing it leaves the group.</summary>
internal sealed class EventBusSubscription(GroupMember member, string queue, ExchangeBroker exchanges, DeadLetterQueues deadLetters) : IEventSubscription
{
    private int _disposed;

    public GroupMember Member => member;

    public async Task<Result<IReadOnlyList<EventDelivery>, EventSubscribeError>> PollAsync(int max, TimeSpan wait, CancellationToken cancellationToken = default)
    {
        var polled = await member.PollAsync(max, wait, cancellationToken);
        if (polled.IsFailure)
            return Result<IReadOnlyList<EventDelivery>, EventSubscribeError>.Failure(Map(polled.Error));

        var deliveries = new List<EventDelivery>(polled.Value.Count);
        foreach (var delivery in polled.Value)
        {
            if (EventHeaders.Of(delivery.Message.Headers) is not { } stamp)
            {
                // Not an event of a version this code reads (published to the exchange by something else): it can never be handled.
                await member.NackAsync(delivery, reason: "not an event: no __event headers of a version this code reads", cancellationToken: CancellationToken.None, retryable: false);
                continue;
            }

            deliveries.Add(new EventDelivery(
                stamp.MessageId, delivery.RoutingKey ?? "", stamp.Source, stamp.AggregateId, stamp.Sequence, stamp.OccurredAt, stamp.CorrelationId,
                delivery.Attempt, delivery.PartitionId, delivery.Offset, delivery.Message.Value ?? [])
            {
                Handle = delivery,
            });
        }

        return Result<IReadOnlyList<EventDelivery>, EventSubscribeError>.Success(deliveries);
    }

    public async Task<Result<bool, EventSubscribeError>> AckAsync(EventDelivery delivery, CancellationToken cancellationToken = default)
    {
        var acked = await member.AckAsync(Of(delivery), cancellationToken);
        return acked.IsSuccess ? Result<bool, EventSubscribeError>.Success(true) : Result<bool, EventSubscribeError>.Failure(Map(acked.Error));
    }

    public async Task<Result<bool, EventSubscribeError>> NackAsync(EventDelivery delivery, string reason, bool retryable, CancellationToken cancellationToken = default)
    {
        var nacked = await member.NackAsync(Of(delivery), reason: reason, cancellationToken: cancellationToken, retryable: retryable);
        return nacked.IsSuccess ? Result<bool, EventSubscribeError>.Success(true) : Result<bool, EventSubscribeError>.Failure(Map(nacked.Error));
    }

    /// <summary>
    /// Per partition of the handler's queue (sealed ones included) and of its consumer group's dead-letter queues (a redrive
    /// delivers from there), its log start: the lowest offset any delivery, retry, MSG 6 rewind or MSG 5 redrive can still
    /// reach. A partition whose log retention has deleted entirely (retired) reports <see cref="long.MaxValue"/>: nothing in
    /// it can be delivered again.
    /// </summary>
    public async Task<Result<IReadOnlyList<RedeliverablePosition>, EventSubscribeError>> RedeliverableFromAsync(CancellationToken cancellationToken = default)
    {
        if (Volatile.Read(ref _disposed) != 0)
            return Result<IReadOnlyList<RedeliverablePosition>, EventSubscribeError>.Failure(new EventSubscribeError(EventSubscribeErrorCode.Gone, "The subscription was disposed."));
        if (exchanges.FindQueue(queue) is not { } state)
            return Result<IReadOnlyList<RedeliverablePosition>, EventSubscribeError>.Failure(new EventSubscribeError(EventSubscribeErrorCode.Gone, $"Queue '{queue}' does not exist."));

        var positions = new List<RedeliverablePosition>();
        AddPartitions(state.Topic, positions);
        foreach (var dlq in await deadLetters.OfGroupAsync(member.GroupId, cancellationToken))
            AddPartitions(dlq.Topic, positions);
        return Result<IReadOnlyList<RedeliverablePosition>, EventSubscribeError>.Success(positions);

        static void AddPartitions(Crossdock.Messaging.Broker.TopicLog topic, List<RedeliverablePosition> positions) =>
            positions.AddRange(topic.Layout.Partitions.Select(p => new RedeliverablePosition(p.Id, topic.Handle(p.Id)?.Log is { } log ? log.LogStartOffset : long.MaxValue)));
    }

    /// <summary>
    /// The queue topic's retention.ms (as configured on the topic), or <see cref="TimeSpan.MaxValue"/> when its cleanup
    /// policy deletes nothing by age (compact only) or the value is beyond it.
    /// </summary>
    public Task<Result<TimeSpan, EventSubscribeError>> QueueRetentionAsync(CancellationToken cancellationToken = default)
    {
        if (Volatile.Read(ref _disposed) != 0)
            return Task.FromResult(Result<TimeSpan, EventSubscribeError>.Failure(new EventSubscribeError(EventSubscribeErrorCode.Gone, "The subscription was disposed.")));
        if (exchanges.FindQueue(queue) is not { } state)
            return Task.FromResult(Result<TimeSpan, EventSubscribeError>.Failure(new EventSubscribeError(EventSubscribeErrorCode.Gone, $"Queue '{queue}' does not exist.")));
        return Task.FromResult(Result<TimeSpan, EventSubscribeError>.Success(RetentionOf(state.Topic.Definition.Config)));
    }

    internal static TimeSpan RetentionOf(Crossdock.Messaging.Storage.LogConfig config) =>
        config.DeletesOldSegments && config.RetentionMs <= (long)TimeSpan.MaxValue.TotalMilliseconds ? TimeSpan.FromMilliseconds(config.RetentionMs) : TimeSpan.MaxValue;

    public ValueTask DisposeAsync()
    {
        if (Interlocked.Exchange(ref _disposed, 1) == 0)
            member.Leave();
        return ValueTask.CompletedTask;
    }

    private static GroupDelivery Of(EventDelivery delivery) =>
        delivery.Handle as GroupDelivery ?? throw new ArgumentException("The delivery did not come from this broker.", nameof(delivery));

    private static EventSubscribeError Map(ConsumerError error) => error.Code switch
    {
        ConsumerErrorCode.MemberGone or ConsumerErrorCode.GroupNotFound => new EventSubscribeError(EventSubscribeErrorCode.Gone, error.Message),
        ConsumerErrorCode.LeaseExpired => new EventSubscribeError(EventSubscribeErrorCode.LeaseExpired, error.Message),
        _ => new EventSubscribeError(EventSubscribeErrorCode.Refused, $"{error.Code}: {error.Message}"),
    };
}
