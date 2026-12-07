using System.Data;
using System.Text;
using Crossdock.Contracts;
using Crossdock.Messaging.Broker;
using Crossdock.Messaging.Data;
using Crossdock.Messaging.Data.Entities;
using Crossdock.Messaging.Groups.Priority;
using Crossdock.Messaging.Storage;
using Crossdock.Messaging.Topics;
using Microsoft.EntityFrameworkCore;

namespace Crossdock.Messaging.Exchanges;

/// <summary>
/// The exchange, queue and binding commands, and publishing. Each validates like any command and returns a typed error for
/// an expected failure. Metadata changes hold the broker's binding lock and save through the change log, so the caller's
/// scope needs an actor. Internal to the module (no Contracts type, no HTTP).
/// </summary>
/// <remarks>
/// A binding's identity (source, destination and rule) spans the binding table and its subtype tables, and for a headers
/// binding a set of rows, so no single unique index can express "no duplicate binding". Bind refuses a duplicate in C#, in
/// a serializable transaction, under the binding lock; the same holds for "exactly one destination" and "the rule fits the
/// exchange type" (rule 6 bans triggers).
/// </remarks>
internal sealed class ExchangeCommands(
    MessagingDbContext db, ExchangeRegistry registry, TopicCommands topicCommands, ExchangeBroker broker, MessageBroker topics, TimeProvider time)
{
    // ---- Exchanges ----

    public async Task<Result<ExchangeDefinition, ExchangeError>> HandleAsync(DeclareExchange command, CancellationToken cancellationToken = default)
    {
        if (NameProblem(command.Name, isQueue: false) is { } nameProblem)
            return Fail<ExchangeDefinition>(ExchangeErrorCode.InvalidName, nameProblem);
        if (command.AlternateExchange is { } alternateName && alternateName == command.Name)
            return Fail<ExchangeDefinition>(ExchangeErrorCode.InvalidName, $"Exchange '{command.Name}' cannot be its own alternate exchange.");
        if (command.AlternateExchange == ExchangeNames.DefaultExchange)
            return Fail<ExchangeDefinition>(ExchangeErrorCode.InvalidName, "The default exchange cannot be an alternate exchange.");
        var config = command.Config ?? LogConfig.Default;
        if (config.CleanupPolicy != CleanupPolicy.Delete || config.RetentionBytes is not null)
            return Fail<ExchangeDefinition>(ExchangeErrorCode.InvalidConfig,
                "An exchange log is never compacted and has no retention of its own: only the retention hold (its queues' pointers) deletes its segments. Use the delete policy and no retention bytes.");

        await broker.EnsureInitializedAsync(cancellationToken);
        using (await broker.LockMetadataAsync(cancellationToken))
        {
            Guid? alternateId = null;
            if (command.AlternateExchange is { } alternate)
            {
                if (await registry.FindExchangeAsync(alternate, cancellationToken) is not { } found)
                    return Fail<ExchangeDefinition>(ExchangeErrorCode.ExchangeNotFound, $"Alternate exchange '{alternate}' does not exist.");
                alternateId = found.Id;
            }

            if (await registry.FindExchangeAsync(command.Name, cancellationToken) is { } existing)
            {
                return existing.Type == command.Type && existing.AlternateExchange == command.AlternateExchange
                    ? Result<ExchangeDefinition, ExchangeError>.Success(existing)
                    : Fail<ExchangeDefinition>(ExchangeErrorCode.AlreadyExists,
                        $"Exchange '{command.Name}' exists as a {existing.Type} exchange with alternate {existing.AlternateExchange ?? "(none)"}; it was declared as {command.Type} with alternate {command.AlternateExchange ?? "(none)"}.");
            }

            // A deleted exchange's log that queues still reference is taken over by the new exchange of the same name.
            var topicName = ExchangeNames.ExchangeTopic(command.Name);
            var topicId = (await topics.GetTopicAsync(topicName, cancellationToken))?.Id;
            if (topicId is null)
            {
                var staged = topicCommands.Stage(new CreateTopic(topicName, ExchangeBroker.ExchangeLogConfig(config), command.Partitions, command.Bounds, command.Autoscale));
                if (staged.IsFailure)
                    return Fail<ExchangeDefinition>(TopicProblem(staged.Error), staged.Error.Message);
                topicId = staged.Value.Id;
            }

            var exchange = new Exchange
            {
                Id = BrokerIds.New(time), Name = command.Name, TypeCode = ExchangeNames.Code(command.Type),
                CreatedAt = time.GetUtcNow().UtcDateTime, ExchangeTopicId = topicId.Value,
            };
            db.Exchanges.Add(exchange);
            if (alternateId is { } alternateExchangeId)
                db.ExchangeAlternates.Add(new ExchangeAlternate { ExchangeId = exchange.Id, AlternateExchangeId = alternateExchangeId });
            await db.SaveChangesAsync(cancellationToken);

            var log = await topics.GetTopicAsync(topicName, cancellationToken) ?? throw new InvalidOperationException($"Topic {topicName} was not created.");
            broker.ExchangeDeclared(log);
            return Result<ExchangeDefinition, ExchangeError>.Success(new ExchangeDefinition(exchange.Id, exchange.Name, command.Type, topicId.Value, command.AlternateExchange));
        }
    }

    public async Task<Result<ExchangeDeleted, ExchangeError>> HandleAsync(DeleteExchange command, CancellationToken cancellationToken = default)
    {
        if (command.Name == ExchangeNames.DefaultExchange)
            return Fail<ExchangeDeleted>(ExchangeErrorCode.InvalidName, "The default exchange is built in and cannot be deleted.");

        await broker.EnsureInitializedAsync(cancellationToken);
        using (await broker.LockMetadataAsync(cancellationToken))
        {
            if (await registry.FindExchangeAsync(command.Name, cancellationToken) is not { } exchange)
                return Fail<ExchangeDeleted>(ExchangeErrorCode.ExchangeNotFound, $"No exchange is named '{command.Name}'.");
            var users = await registry.ExchangesWithAlternateAsync(exchange.Id, cancellationToken);
            if (users.Count > 0)
                return Fail<ExchangeDeleted>(ExchangeErrorCode.InUse, $"Exchange '{command.Name}' is the alternate exchange of {string.Join(", ", users.Order(StringComparer.Ordinal).Select(u => $"'{u}'"))}; change or delete those first.");

            var bindings = await db.Bindings.Where(b => b.ExchangeId == exchange.Id).Select(b => b.Id).ToListAsync(cancellationToken);
            bindings.AddRange(await db.BindingExchangeTargets.Where(t => t.DestinationExchangeId == exchange.Id).Select(t => t.BindingId).ToListAsync(cancellationToken));
            await StageDeleteBindingsAsync(bindings.Distinct(), cancellationToken);
            if (await db.ExchangeAlternates.FindAsync([exchange.Id], cancellationToken) is { } alternate)
                db.ExchangeAlternates.Remove(alternate);
            db.Exchanges.Remove(await db.Exchanges.SingleAsync(e => e.Id == exchange.Id, cancellationToken));
            await db.SaveChangesAsync(cancellationToken);

            broker.ExchangeDeleted(command.Name);
            return Result<ExchangeDeleted, ExchangeError>.Success(new ExchangeDeleted(exchange.Id, exchange.Name));
        }
    }

    // ---- Queues ----

    public async Task<Result<QueueDefinition, ExchangeError>> HandleAsync(DeclareQueue command, CancellationToken cancellationToken = default)
    {
        if (NameProblem(command.Name, isQueue: true) is { } nameProblem)
            return Fail<QueueDefinition>(ExchangeErrorCode.InvalidName, nameProblem);
        if (command.Config is { Compacts: true })
            return Fail<QueueDefinition>(ExchangeErrorCode.InvalidConfig, "A queue cannot be compacted: its retention is by age or size (the delete policy).");
        if (command.Ttl is { } ttl && TopicCommands.TtlProblem(ttl) is { } ttlProblem)
            return Fail<QueueDefinition>(ExchangeErrorCode.InvalidTtl, ttlProblem);
        if (command.Lanes is { } weights && weights.Validate() is { Count: > 0 } laneProblems)
            return Fail<QueueDefinition>(ExchangeErrorCode.InvalidLanes, string.Join(" ", laneProblems));

        await broker.EnsureInitializedAsync(cancellationToken);
        using (await broker.LockMetadataAsync(cancellationToken))
        {
            if (await registry.FindQueueAsync(command.Name, cancellationToken) is { } existing)
            {
                var current = broker.FindQueue(command.Name)?.Topic.Definition;
                var same = (command.Config is null || command.Config == current?.Config)
                    && (command.Ttl is null || TopicCommands.ToMs(command.Ttl.Value) == current?.TtlMs)
                    && (command.Lanes is null || command.Lanes == existing.Lanes);
                return same
                    ? Result<QueueDefinition, ExchangeError>.Success(existing)
                    : Fail<QueueDefinition>(ExchangeErrorCode.AlreadyExists, $"Queue '{command.Name}' exists with a different log configuration, time to live or lanes.");
            }

            var staged = topicCommands.Stage(new CreateTopic(
                ExchangeNames.QueueTopic(command.Name), command.Config ?? LogConfig.Default, command.Partitions, command.Bounds, command.Autoscale, command.Ttl));
            if (staged.IsFailure)
                return Fail<QueueDefinition>(TopicProblem(staged.Error), staged.Error.Message);

            var queue = new Queue { Id = BrokerIds.New(time), Name = command.Name, TopicId = staged.Value.Id };
            db.Queues.Add(queue);
            if (command.Lanes is { } lanes)
                db.QueueLanes.Add(new QueueLanes { QueueId = queue.Id, HighWeight = lanes.High, NormalWeight = lanes.Normal, LowWeight = lanes.Low });
            await db.SaveChangesAsync(cancellationToken);

            var definition = new QueueDefinition(queue.Id, queue.Name, queue.TopicId, command.Lanes);
            var topic = await topics.GetTopicAsync(definition.TopicName, cancellationToken) ?? throw new InvalidOperationException($"Topic {definition.TopicName} was not created.");
            broker.QueueDeclared(definition, topic);
            return Result<QueueDefinition, ExchangeError>.Success(definition);
        }
    }

    public async Task<Result<QueueDeleted, ExchangeError>> HandleAsync(DeleteQueue command, CancellationToken cancellationToken = default)
    {
        await broker.EnsureInitializedAsync(cancellationToken);
        using (await broker.LockMetadataAsync(cancellationToken))
        {
            if (await registry.FindQueueAsync(command.Name, cancellationToken) is not { } queue)
                return Fail<QueueDeleted>(ExchangeErrorCode.QueueNotFound, $"No queue is named '{command.Name}'.");
            var topic = await topics.GetTopicAsync(queue.TopicName, cancellationToken);

            var bindings = await db.BindingQueueTargets.Where(t => t.QueueId == queue.Id).Select(t => t.BindingId).ToListAsync(cancellationToken);
            await StageDeleteBindingsAsync(bindings, cancellationToken);
            if (await db.QueueLanes.FindAsync([queue.Id], cancellationToken) is { } lanes)
                db.QueueLanes.Remove(lanes);
            db.Queues.Remove(await db.Queues.SingleAsync(q => q.Id == queue.Id, cancellationToken));
            if (topic is null)
            {
                await db.SaveChangesAsync(cancellationToken);
            }
            else
            {
                using (await topic.LockStructureAsync(cancellationToken))
                {
                    await topicCommands.StageDeleteAsync(topic.Id, cancellationToken);
                    await db.SaveChangesAsync(cancellationToken);
                    broker.QueueDeleted(queue);
                    topics.Remove(topic);
                    return Result<QueueDeleted, ExchangeError>.Success(new QueueDeleted(queue.Id, queue.Name));
                }
            }

            broker.QueueDeleted(queue);
            return Result<QueueDeleted, ExchangeError>.Success(new QueueDeleted(queue.Id, queue.Name));
        }
    }

    /// <summary>
    /// MSG 7: changes a queue's time to live (new pointers get it) or its lane weights (groups serve by them from their next
    /// poll). Lanes cannot be added to a queue declared without them.
    /// </summary>
    public async Task<Result<QueueDefinition, ExchangeError>> HandleAsync(ChangeQueue command, CancellationToken cancellationToken = default)
    {
        if (command.Ttl is TtlChange.Set { Ttl: var ttl } && TopicCommands.TtlProblem(ttl) is { } ttlProblem)
            return Fail<QueueDefinition>(ExchangeErrorCode.InvalidTtl, ttlProblem);
        if (command.Lanes is { } weights && weights.Validate() is { Count: > 0 } laneProblems)
            return Fail<QueueDefinition>(ExchangeErrorCode.InvalidLanes, string.Join(" ", laneProblems));

        await broker.EnsureInitializedAsync(cancellationToken);
        using (await broker.LockMetadataAsync(cancellationToken))
        {
            if (await registry.FindQueueAsync(command.Name, cancellationToken) is not { } queue)
                return Fail<QueueDefinition>(ExchangeErrorCode.QueueNotFound, $"No queue is named '{command.Name}'.");
            var topic = await topics.GetTopicAsync(queue.TopicName, cancellationToken)
                ?? throw new InvalidOperationException($"The topic of queue '{queue.Name}' is gone.");
            if (command.Lanes is not null && queue.Lanes is null)
                return Fail<QueueDefinition>(ExchangeErrorCode.LanesFixed, $"Queue '{queue.Name}' was declared without lanes; lanes cannot be added later.");

            long? ttlMs = topic.Definition.TtlMs;
            if (command.Ttl is { } change)
                ttlMs = await topicCommands.ApplyTtlAsync(queue.TopicId, change, cancellationToken);
            var changed = queue;
            if (command.Lanes is { } lanes)
            {
                var row = await db.QueueLanes.SingleAsync(l => l.QueueId == queue.Id, cancellationToken);
                (row.HighWeight, row.NormalWeight, row.LowWeight) = (lanes.High, lanes.Normal, lanes.Low);
                changed = queue with { Lanes = lanes };
            }

            await db.SaveChangesAsync(cancellationToken);
            topic.Apply(topic.Definition with { TtlMs = ttlMs });
            broker.QueueDeclared(changed, topic);
            return Result<QueueDefinition, ExchangeError>.Success(changed);
        }
    }

    // ---- Bindings ----

    public async Task<Result<BindingInfo, ExchangeError>> HandleAsync(Bind command, CancellationToken cancellationToken = default)
    {
        if (command.Source == ExchangeNames.DefaultExchange)
            return Fail<BindingInfo>(ExchangeErrorCode.InvalidName, "The default exchange binds every queue by its name; it takes no other bindings.");
        if (command.Destination is BindingDestination.ToExchange { Exchange: ExchangeNames.DefaultExchange })
            return Fail<BindingInfo>(ExchangeErrorCode.InvalidName, "The default exchange cannot be a binding's destination.");

        await broker.EnsureInitializedAsync(cancellationToken);
        using (await broker.LockMetadataAsync(cancellationToken))
        {
            await using var transaction = await db.Database.BeginTransactionAsync(IsolationLevel.Serializable, cancellationToken);
            if (await registry.FindExchangeAsync(command.Source, cancellationToken) is not { } source)
                return Fail<BindingInfo>(ExchangeErrorCode.ExchangeNotFound, $"No exchange is named '{command.Source}'.");
            if (RuleProblem(source.Type, command.Rule) is { } ruleProblem)
                return Fail<BindingInfo>(ExchangeErrorCode.InvalidRule, ruleProblem);

            Guid destinationId;
            switch (command.Destination)
            {
                case BindingDestination.ToQueue toQueue:
                    if (await registry.FindQueueAsync(toQueue.Queue, cancellationToken) is not { } queue)
                        return Fail<BindingInfo>(ExchangeErrorCode.QueueNotFound, $"No queue is named '{toQueue.Queue}'.");
                    destinationId = queue.Id;
                    break;
                case BindingDestination.ToExchange toExchange:
                    if (await registry.FindExchangeAsync(toExchange.Exchange, cancellationToken) is not { } destination)
                        return Fail<BindingInfo>(ExchangeErrorCode.ExchangeNotFound, $"No exchange is named '{toExchange.Exchange}'.");
                    if (destination.Id == source.Id || await ReachesAsync(destination.Id, source.Id, cancellationToken))
                        return Fail<BindingInfo>(ExchangeErrorCode.Cycle,
                            destination.Id == source.Id
                                ? $"Binding exchange '{command.Source}' to itself would make a cycle."
                                : $"Binding exchange '{command.Source}' to exchange '{toExchange.Exchange}' would make a cycle: '{toExchange.Exchange}' already routes to '{command.Source}'.");
                    destinationId = destination.Id;
                    break;
                default:
                    return Fail<BindingInfo>(ExchangeErrorCode.InvalidRule, "A binding needs a destination.");
            }

            var snapshot = await registry.LoadSnapshotAsync(source.Id, cancellationToken)
                ?? throw new InvalidOperationException($"Exchange {source.Id} vanished under the binding lock.");
            if (snapshot.Bindings.Any(b => b.Destination == command.Destination && b.Rule.SameIdentity(command.Rule)))
                return Fail<BindingInfo>(ExchangeErrorCode.BindingExists, $"Exchange '{command.Source}' is already bound to {command.Destination} with that rule.");

            var binding = new Binding { Id = BrokerIds.New(time), ExchangeId = source.Id, CreatedAt = time.GetUtcNow().UtcDateTime };
            db.Bindings.Add(binding);
            if (command.Destination is BindingDestination.ToQueue)
                db.BindingQueueTargets.Add(new BindingQueueTarget { BindingId = binding.Id, QueueId = destinationId });
            else
                db.BindingExchangeTargets.Add(new BindingExchangeTarget { BindingId = binding.Id, DestinationExchangeId = destinationId });
            switch (command.Rule)
            {
                case BindingRule.RoutingKey key:
                    db.BindingRoutingKeys.Add(new BindingRoutingKey { BindingId = binding.Id, Pattern = key.Pattern });
                    break;
                case BindingRule.Headers headers:
                    db.BindingHeaderModes.Add(new BindingHeaderMode { BindingId = binding.Id, ModeCode = ExchangeNames.Code(headers.Mode) });
                    foreach (var (name, value) in headers.Args)
                        db.BindingHeaderArgs.Add(new BindingHeaderArg { BindingId = binding.Id, Name = name, Value = value });
                    break;
                case BindingRule.Weight weight:
                    db.BindingWeights.Add(new BindingWeight { BindingId = binding.Id, Weight = weight.Points });
                    break;
            }

            await db.SaveChangesAsync(cancellationToken);
            await transaction.CommitAsync(cancellationToken);
            broker.Invalidate(); // the next message sees the new binding
            return Result<BindingInfo, ExchangeError>.Success(new BindingInfo(binding.Id, command.Source, command.Destination, command.Rule, binding.CreatedAt));
        }
    }

    public async Task<Result<BindingInfo, ExchangeError>> HandleAsync(Unbind command, CancellationToken cancellationToken = default)
    {
        await broker.EnsureInitializedAsync(cancellationToken);
        using (await broker.LockMetadataAsync(cancellationToken))
        {
            if (await registry.FindExchangeAsync(command.Source, cancellationToken) is not { } source)
                return Fail<BindingInfo>(ExchangeErrorCode.ExchangeNotFound, $"No exchange is named '{command.Source}'.");
            var snapshot = await registry.LoadSnapshotAsync(source.Id, cancellationToken)
                ?? throw new InvalidOperationException($"Exchange {source.Id} vanished under the binding lock.");
            var binding = snapshot.Bindings.FirstOrDefault(b => b.Destination == command.Destination && b.Rule.SameIdentity(command.Rule));
            if (binding is null)
                return Fail<BindingInfo>(ExchangeErrorCode.BindingNotFound, $"Exchange '{command.Source}' has no binding to {command.Destination} with that rule.");

            await StageDeleteBindingsAsync([binding.Id], cancellationToken);
            await db.SaveChangesAsync(cancellationToken);
            broker.Invalidate();
            return Result<BindingInfo, ExchangeError>.Success(binding);
        }
    }

    /// <summary>Whether <paramref name="target"/> can be reached from <paramref name="from"/> through exchange-to-exchange bindings.</summary>
    private async Task<bool> ReachesAsync(Guid from, Guid target, CancellationToken cancellationToken)
    {
        var visited = new HashSet<Guid> { from };
        var pending = new Queue<Guid>([from]);
        while (pending.TryDequeue(out var current))
        {
            foreach (var next in await registry.DestinationExchangesAsync(current, cancellationToken))
            {
                if (next == target)
                    return true;
                if (visited.Add(next))
                    pending.Enqueue(next);
            }
        }

        return false;
    }

    /// <summary>Marks bindings and all their subtype rows for deletion (through EF, so the change log records each one).</summary>
    private async Task StageDeleteBindingsAsync(IEnumerable<Guid> bindingIds, CancellationToken cancellationToken)
    {
        foreach (var id in bindingIds)
        {
            db.BindingHeaderArgs.RemoveRange(await db.BindingHeaderArgs.Where(a => a.BindingId == id).ToListAsync(cancellationToken));
            if (await db.BindingHeaderModes.FindAsync([id], cancellationToken) is { } mode)
                db.BindingHeaderModes.Remove(mode);
            if (await db.BindingRoutingKeys.FindAsync([id], cancellationToken) is { } key)
                db.BindingRoutingKeys.Remove(key);
            if (await db.BindingWeights.FindAsync([id], cancellationToken) is { } weight)
                db.BindingWeights.Remove(weight);
            if (await db.BindingQueueTargets.FindAsync([id], cancellationToken) is { } queueTarget)
                db.BindingQueueTargets.Remove(queueTarget);
            if (await db.BindingExchangeTargets.FindAsync([id], cancellationToken) is { } exchangeTarget)
                db.BindingExchangeTargets.Remove(exchangeTarget);
            if (await db.Bindings.FindAsync([id], cancellationToken) is { } binding)
                db.Bindings.Remove(binding);
        }
    }

    // ---- Publish ----

    /// <summary>Publishes a message to an exchange (see <see cref="ExchangeBroker.PublishAsync"/>).</summary>
    public Task<Result<Routed, ExchangeError>> HandleAsync(PublishToExchange command, CancellationToken cancellationToken = default) =>
        broker.PublishAsync(command, cancellationToken);

    // ---- Validation ----

    private static string? NameProblem(string name, bool isQueue)
    {
        if (!isQueue && name == ExchangeNames.DefaultExchange)
            return "The default exchange (the empty name) is built in and cannot be declared.";
        var valid = isQueue ? ExchangeNames.IsValidQueue(name) : ExchangeNames.IsValidExchange(name);
        var max = isQueue ? ExchangeNames.MaxQueueLength : ExchangeNames.MaxExchangeLength;
        return valid ? null : $"'{name}' is not a valid {(isQueue ? "queue" : "exchange")} name: use 1 to {max} characters from a-z, A-Z, 0-9, '.', '_' and '-'.";
    }

    /// <summary>Why the rule does not fit an exchange of type <paramref name="type"/>; null when it does.</summary>
    internal static string? RuleProblem(ExchangeType type, BindingRule rule)
    {
        switch (type, rule)
        {
            case (ExchangeType.Direct or ExchangeType.Topic, BindingRule.RoutingKey key):
                var bytes = Encoding.UTF8.GetByteCount(key.Pattern);
                return bytes <= ExchangeNames.MaxRoutingKeyBytes ? null : $"A routing key or pattern is at most {ExchangeNames.MaxRoutingKeyBytes} bytes; this one is {bytes}.";
            case (ExchangeType.Headers, BindingRule.Headers headers):
                if (!Enum.IsDefined(headers.Mode))
                    return $"'{headers.Mode}' is not a header match mode.";
                return headers.Args.Keys.Any(string.IsNullOrEmpty) ? "A header argument needs a name." : null;
            case (ExchangeType.Fanout, BindingRule.Fanout):
                return null;
            case (ExchangeType.ConsistentHash, BindingRule.Weight weight):
                return weight.Points is >= 1 and <= ExchangeNames.MaxWeight ? null : $"A consistent-hash weight is from 1 to {ExchangeNames.MaxWeight}; it is {weight.Points}.";
            default:
                return $"A {type} exchange takes {Expected(type)} rule, not {rule.GetType().Name}.";
        }

        static string Expected(ExchangeType type) => type switch
        {
            ExchangeType.Direct => "a routing key",
            ExchangeType.Topic => "a routing key pattern",
            ExchangeType.Headers => "a headers",
            ExchangeType.Fanout => "a fanout (empty)",
            _ => "a weight",
        };
    }

    private static ExchangeErrorCode TopicProblem(TopicError error) =>
        error.Code == TopicErrorCode.InvalidName ? ExchangeErrorCode.InvalidName : ExchangeErrorCode.InvalidConfig;

    private static Result<T, ExchangeError> Fail<T>(ExchangeErrorCode code, string message) where T : notnull =>
        Result<T, ExchangeError>.Failure(new ExchangeError(code, message));
}
