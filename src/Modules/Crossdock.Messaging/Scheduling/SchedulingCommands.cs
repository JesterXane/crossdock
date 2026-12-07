using Crossdock.Contracts;
using Crossdock.Infrastructure.ChangeLog;
using Crossdock.Messaging.Broker;
using Crossdock.Messaging.Exchanges;
using Crossdock.Messaging.Topics;

namespace Crossdock.Messaging.Scheduling;

/// <summary>
/// The scheduling commands (MSG 7): schedule a message for a topic, a queue or an exchange; cancel it while it waits; list
/// and inspect. Each validates like any command and returns a typed error for an expected failure; the actor of the scope is
/// recorded in the delay log and the audit. Internal to the module (no Contracts type, no HTTP).
/// </summary>
internal sealed class SchedulingCommands(MessageScheduler scheduler, MessageBroker topics, ExchangeBroker exchanges, IActorContext actor, TimeProvider time)
{
    private string Actor => actor.Actor ?? throw new InvalidOperationException("A scheduling command needs an actor.");

    public async Task<Result<Scheduled, SchedulingError>> HandleAsync(ScheduleMessage command, CancellationToken cancellationToken = default)
    {
        ArgumentNullException.ThrowIfNull(command);
        if (ReservedHeaders.FirstForbidden(command.Message.Headers) is { } reserved)
            return Fail<Scheduled>(SchedulingErrorCode.ReservedHeader, ReservedHeaders.ForbiddenMessage(reserved));
        long? ttlMs = null;
        if (command.Ttl is { } ttl)
        {
            if (TopicCommands.TtlProblem(ttl) is { } problem)
                return Fail<Scheduled>(SchedulingErrorCode.InvalidTtl, problem);
            ttlMs = TopicCommands.ToMs(ttl);
        }

        if (command.Lane is { } lane && !Enum.IsDefined(lane))
            return Fail<Scheduled>(SchedulingErrorCode.InvalidMessage, $"{(byte)lane} is not a lane.");

        await scheduler.EnsureStartedAsync(cancellationToken);
        TargetKind kind;
        Guid targetId;
        string? routingKey = null;
        switch (command.Target)
        {
            case ScheduleTarget.Topic t:
                if (command.Lane is not null)
                    return Fail<Scheduled>(SchedulingErrorCode.LaneNotAllowed, "Lanes belong to queues: a message scheduled for a topic cannot have a lane.");
                if (TopicNames.IsReserved(t.Name) || await topics.GetTopicAsync(t.Name, cancellationToken) is not { } topic)
                    return Fail<Scheduled>(SchedulingErrorCode.TargetNotFound, $"No topic is named '{t.Name}'.");
                (kind, targetId) = (TargetKind.Topic, topic.Id);
                break;
            case ScheduleTarget.Queue q:
                if (command.Message.Value is null)
                    return Fail<Scheduled>(SchedulingErrorCode.InvalidMessage, "A message for a queue needs a value.");
                await exchanges.EnsureInitializedAsync(cancellationToken);
                if (exchanges.FindQueue(q.Name) is not { } queue)
                    return Fail<Scheduled>(SchedulingErrorCode.TargetNotFound, $"No queue is named '{q.Name}'.");
                (kind, targetId) = (TargetKind.Queue, queue.Definition.Id);
                break;
            case ScheduleTarget.Exchange x:
                if (command.Message.Value is null)
                    return Fail<Scheduled>(SchedulingErrorCode.InvalidMessage, "A message for an exchange needs a value.");
                if (x.Name == ExchangeNames.DefaultExchange)
                    return Fail<Scheduled>(SchedulingErrorCode.InvalidMessage, "Schedule a message for a queue by the queue's name, not through the default exchange.");
                if (await exchanges.GetStateAsync(x.Name, cancellationToken) is not { Definition: { } exchange })
                    return Fail<Scheduled>(SchedulingErrorCode.TargetNotFound, $"No exchange is named '{x.Name}'.");
                (kind, targetId, routingKey) = (TargetKind.Exchange, exchange.Id, x.RoutingKey);
                break;
            default:
                return Fail<Scheduled>(SchedulingErrorCode.TargetNotFound, "A scheduled message needs a target.");
        }

        var now = time.GetUtcNow();
        var dueMs = command.When switch
        {
            DeliveryTime.After after => Saturate(now.ToUnixTimeMilliseconds(), after.Delay),
            DeliveryTime.At at => at.Time.ToUnixTimeMilliseconds(),
            _ => now.ToUnixTimeMilliseconds(),
        };
        dueMs = Math.Min(dueMs, MaxDueMs);

        var envelope = new ScheduledEnvelope(
            BrokerIds.New(now), kind, targetId, dueMs, command.Message.Key, command.Message.Value, command.Message.Headers ?? [],
            command.Message.Timestamp, routingKey, ttlMs, command.Lane, Actor)
        {
            ScheduledAtMs = now.ToUnixTimeMilliseconds(),
        };
        return await scheduler.ScheduleAsync(envelope, cancellationToken);
    }

    public Task<Result<ScheduleInfo, SchedulingError>> HandleAsync(CancelScheduled command, CancellationToken cancellationToken = default)
    {
        ArgumentNullException.ThrowIfNull(command);
        return scheduler.CancelAsync(command.ScheduleId, Actor, cancellationToken);
    }

    public async Task<Result<IReadOnlyList<ScheduleInfo>, SchedulingError>> HandleAsync(ListScheduled command, CancellationToken cancellationToken = default)
    {
        ArgumentNullException.ThrowIfNull(command);
        if (command.Limit < 1)
            return Fail<IReadOnlyList<ScheduleInfo>>(SchedulingErrorCode.InvalidLimit, $"The limit must be positive; it is {command.Limit}.");
        return Result<IReadOnlyList<ScheduleInfo>, SchedulingError>.Success(await scheduler.ListAsync(command.Limit, cancellationToken));
    }

    public async Task<Result<ScheduleInfo, SchedulingError>> HandleAsync(InspectScheduled command, CancellationToken cancellationToken = default)
    {
        ArgumentNullException.ThrowIfNull(command);
        return await scheduler.InspectAsync(command.ScheduleId, cancellationToken) is { } info
            ? Result<ScheduleInfo, SchedulingError>.Success(info)
            : Fail<ScheduleInfo>(SchedulingErrorCode.Unknown, $"No message was scheduled with id {command.ScheduleId}.");
    }

    /// <summary>The latest due time a date can hold (there is no maximum delay; a later one waits until then).</summary>
    private static readonly long MaxDueMs = DateTimeOffset.MaxValue.ToUnixTimeMilliseconds();

    /// <summary>now + delay, in Unix ms, without overflow (no maximum delay).</summary>
    private static long Saturate(long nowMs, TimeSpan delay)
    {
        var delayMs = (long)Math.Ceiling(delay.TotalMilliseconds);
        return delayMs > 0 && nowMs > MaxDueMs - delayMs ? MaxDueMs : nowMs + delayMs;
    }

    private static Result<T, SchedulingError> Fail<T>(SchedulingErrorCode code, string message) where T : notnull =>
        Result<T, SchedulingError>.Failure(new SchedulingError(code, message));
}
