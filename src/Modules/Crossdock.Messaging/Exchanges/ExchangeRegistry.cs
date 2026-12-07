using Crossdock.Messaging.Data;
using Crossdock.Messaging.Data.Entities;
using Crossdock.Messaging.Exchanges.Routing;
using Microsoft.EntityFrameworkCore;

namespace Crossdock.Messaging.Exchanges;

/// <summary>An exchange with its compiled bindings, as loaded from the metadata tables.</summary>
internal sealed record ExchangeSnapshot(ExchangeDefinition Definition, Guid? AlternateId, IReadOnlyList<BindingInfo> Bindings, IReadOnlyList<RouteBinding> Routes);

/// <summary>
/// Reads exchanges, queues and bindings from the messaging tables. Every lookup is a primary key or index search (checked
/// by the query-plan test). Changes go through <see cref="ExchangeCommands"/>.
/// </summary>
internal sealed class ExchangeRegistry(MessagingDbContext db)
{
    public async Task<ExchangeDefinition?> FindExchangeAsync(string name, CancellationToken cancellationToken = default)
    {
        var row = await db.Exchanges.AsNoTracking().Where(e => e.Name == name).SingleOrDefaultAsync(cancellationToken);
        return row is null ? null : await DefinitionAsync(row, cancellationToken);
    }

    public async Task<ExchangeDefinition?> FindExchangeAsync(Guid id, CancellationToken cancellationToken = default)
    {
        var row = await db.Exchanges.AsNoTracking().Where(e => e.Id == id).SingleOrDefaultAsync(cancellationToken);
        return row is null ? null : await DefinitionAsync(row, cancellationToken);
    }

    /// <summary>The exchange whose log is the topic <paramref name="topicId"/>; null for the default exchange's log or a deleted exchange's.</summary>
    public async Task<ExchangeDefinition?> FindExchangeByTopicAsync(Guid topicId, CancellationToken cancellationToken = default)
    {
        var row = await db.Exchanges.AsNoTracking().Where(e => e.ExchangeTopicId == topicId).SingleOrDefaultAsync(cancellationToken);
        return row is null ? null : await DefinitionAsync(row, cancellationToken);
    }

    private async Task<ExchangeDefinition> DefinitionAsync(Exchange row, CancellationToken cancellationToken)
    {
        var alternate = await (
                from a in db.ExchangeAlternates.AsNoTracking()
                join e in db.Exchanges on a.AlternateExchangeId equals e.Id
                where a.ExchangeId == row.Id
                select e.Name)
            .SingleOrDefaultAsync(cancellationToken);
        return new ExchangeDefinition(row.Id, row.Name, ExchangeNames.ParseType(row.TypeCode), row.ExchangeTopicId, alternate);
    }

    /// <summary>The exchange with every binding from it, compiled for routing.</summary>
    public async Task<ExchangeSnapshot?> LoadSnapshotAsync(Guid exchangeId, CancellationToken cancellationToken = default)
    {
        var definition = await FindExchangeAsync(exchangeId, cancellationToken);
        if (definition is null)
            return null;
        var alternateId = await db.ExchangeAlternates.AsNoTracking().Where(a => a.ExchangeId == exchangeId)
            .Select(a => (Guid?)a.AlternateExchangeId).SingleOrDefaultAsync(cancellationToken);

        var bindings = await db.Bindings.AsNoTracking().Where(b => b.ExchangeId == exchangeId).ToListAsync(cancellationToken);
        var queueTargets = await (
                from t in db.BindingQueueTargets.AsNoTracking()
                join b in db.Bindings on t.BindingId equals b.Id
                join q in db.Queues on t.QueueId equals q.Id
                where b.ExchangeId == exchangeId
                select new { t.BindingId, q.Id, q.Name })
            .ToDictionaryAsync(t => t.BindingId, cancellationToken);
        var exchangeTargets = await (
                from t in db.BindingExchangeTargets.AsNoTracking()
                join b in db.Bindings on t.BindingId equals b.Id
                join e in db.Exchanges on t.DestinationExchangeId equals e.Id
                where b.ExchangeId == exchangeId
                select new { t.BindingId, e.Id, e.Name })
            .ToDictionaryAsync(t => t.BindingId, cancellationToken);
        var keys = await (
                from k in db.BindingRoutingKeys.AsNoTracking()
                join b in db.Bindings on k.BindingId equals b.Id
                where b.ExchangeId == exchangeId
                select k)
            .ToDictionaryAsync(k => k.BindingId, k => k.Pattern, cancellationToken);
        var modes = await (
                from m in db.BindingHeaderModes.AsNoTracking()
                join b in db.Bindings on m.BindingId equals b.Id
                where b.ExchangeId == exchangeId
                select m)
            .ToDictionaryAsync(m => m.BindingId, m => m.ModeCode, cancellationToken);
        var args = (await (
                from a in db.BindingHeaderArgs.AsNoTracking()
                join b in db.Bindings on a.BindingId equals b.Id
                where b.ExchangeId == exchangeId
                select a)
            .ToListAsync(cancellationToken)).ToLookup(a => a.BindingId);
        var weights = await (
                from w in db.BindingWeights.AsNoTracking()
                join b in db.Bindings on w.BindingId equals b.Id
                where b.ExchangeId == exchangeId
                select w)
            .ToDictionaryAsync(w => w.BindingId, w => w.Weight, cancellationToken);

        var infos = new List<BindingInfo>();
        var routes = new List<RouteBinding>();
        foreach (var binding in bindings.OrderBy(b => b.Id))
        {
            BindingDestination destination;
            Destination route;
            if (queueTargets.TryGetValue(binding.Id, out var queue))
            {
                destination = new BindingDestination.ToQueue(queue.Name);
                route = Destination.Queue(queue.Id);
            }
            else if (exchangeTargets.TryGetValue(binding.Id, out var exchange))
            {
                destination = new BindingDestination.ToExchange(exchange.Name);
                route = Destination.Exchange(exchange.Id);
            }
            else
            {
                throw new InvalidOperationException($"Binding {binding.Id} has no destination row.");
            }

            BindingRule rule = definition.Type switch
            {
                ExchangeType.Direct or ExchangeType.Topic when keys.TryGetValue(binding.Id, out var pattern) => new BindingRule.RoutingKey(pattern),
                ExchangeType.Headers when modes.TryGetValue(binding.Id, out var mode) => new BindingRule.Headers(
                    ExchangeNames.ParseMode(mode), args[binding.Id].ToDictionary(a => a.Name, a => a.Value, StringComparer.Ordinal)),
                ExchangeType.Fanout => new BindingRule.Fanout(),
                ExchangeType.ConsistentHash when weights.TryGetValue(binding.Id, out var weight) => new BindingRule.Weight(weight),
                _ => throw new InvalidOperationException($"Binding {binding.Id} has no rule row for a {definition.Type} exchange."),
            };

            infos.Add(new BindingInfo(binding.Id, definition.Name, destination, rule, DateTime.SpecifyKind(binding.CreatedAt, DateTimeKind.Utc)));
            routes.Add(new RouteBinding(binding.Id, route, rule));
        }

        return new ExchangeSnapshot(definition, alternateId, infos, routes);
    }

    /// <summary>The exchanges that exchange <paramref name="exchangeId"/> sends to through exchange-to-exchange bindings.</summary>
    public Task<List<Guid>> DestinationExchangesAsync(Guid exchangeId, CancellationToken cancellationToken = default) =>
        (from t in db.BindingExchangeTargets.AsNoTracking()
         join b in db.Bindings on t.BindingId equals b.Id
         where b.ExchangeId == exchangeId
         select t.DestinationExchangeId).Distinct().ToListAsync(cancellationToken);

    /// <summary>The names of the exchanges whose alternate is <paramref name="exchangeId"/>.</summary>
    public Task<List<string>> ExchangesWithAlternateAsync(Guid exchangeId, CancellationToken cancellationToken = default) =>
        (from a in db.ExchangeAlternates.AsNoTracking()
         join e in db.Exchanges on a.ExchangeId equals e.Id
         where a.AlternateExchangeId == exchangeId
         select e.Name).ToListAsync(cancellationToken);

    public async Task<QueueDefinition?> FindQueueAsync(string name, CancellationToken cancellationToken = default)
    {
        var row = await db.Queues.AsNoTracking().Where(q => q.Name == name).SingleOrDefaultAsync(cancellationToken);
        return row is null ? null : await WithLanesAsync(row, cancellationToken);
    }

    public async Task<QueueDefinition?> FindQueueByTopicAsync(Guid topicId, CancellationToken cancellationToken = default)
    {
        var row = await db.Queues.AsNoTracking().Where(q => q.TopicId == topicId).SingleOrDefaultAsync(cancellationToken);
        return row is null ? null : await WithLanesAsync(row, cancellationToken);
    }

    /// <summary>The queue with its lane weights (MSG 7), when it has lanes.</summary>
    private async Task<QueueDefinition> WithLanesAsync(Data.Entities.Queue row, CancellationToken cancellationToken)
    {
        var lanes = await db.QueueLanes.AsNoTracking().Where(l => l.QueueId == row.Id).SingleOrDefaultAsync(cancellationToken);
        return new QueueDefinition(
            row.Id, row.Name, row.TopicId, lanes is null ? null : new Groups.Priority.LaneWeights(lanes.HighWeight, lanes.NormalWeight, lanes.LowWeight));
    }

    /// <summary>
    /// The names of the topics whose name starts with <paramref name="prefix"/> (internal topics: exchange logs or queues). A
    /// range search on the unique name index: from the prefix up to the prefix with its last character incremented.
    /// </summary>
    public Task<List<string>> TopicNamesWithPrefixAsync(string prefix, CancellationToken cancellationToken = default)
    {
        var upper = prefix[..^1] + (char)(prefix[^1] + 1);
        return db.Topics.AsNoTracking()
            .Where(t => string.Compare(t.Name, prefix) >= 0 && string.Compare(t.Name, upper) < 0)
            .Select(t => t.Name)
            .ToListAsync(cancellationToken);
    }

    /// <summary>The topic that holds partition <paramref name="partitionId"/>, by name; null when there is none.</summary>
    public Task<string?> TopicOfPartitionAsync(Guid partitionId, CancellationToken cancellationToken = default) =>
        (from p in db.Partitions.AsNoTracking()
         join t in db.Topics on p.TopicId equals t.Id
         where p.Id == partitionId
         select t.Name).SingleOrDefaultAsync(cancellationToken);
}
