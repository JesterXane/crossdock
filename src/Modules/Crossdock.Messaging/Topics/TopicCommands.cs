using Crossdock.Contracts;
using Crossdock.Messaging.Broker;
using Crossdock.Messaging.Data;
using Crossdock.Messaging.Data.Entities;
using Crossdock.Messaging.Storage;
using Microsoft.EntityFrameworkCore;

namespace Crossdock.Messaging.Topics;

/// <summary>Creates a topic with <paramref name="Partitions"/> partitions over equal hash ranges.</summary>
/// <remarks>MSG 7: <paramref name="Ttl"/> is the topic's time to live (none when null).</remarks>
internal sealed record CreateTopic(
    string Name, LogConfig? Config = null, int Partitions = 1, PartitionBounds? Bounds = null, AutoscaleSettings? Autoscale = null, TimeSpan? Ttl = null);

/// <summary>Changes a topic's log configuration, partition bounds, auto-scaling or (MSG 7) time to live. A null part is left as it is.</summary>
internal sealed record ChangeTopic(
    string Name, LogConfig? Config = null, PartitionBounds? Bounds = null, AutoscaleChange? Autoscale = null, TtlChange? Ttl = null);

/// <summary>MSG 7: sets a topic's or queue's time to live, or removes it.</summary>
internal abstract record TtlChange
{
    public sealed record Set(TimeSpan Ttl) : TtlChange;

    public sealed record Remove : TtlChange;
}

/// <summary>Turns auto-scaling on (or changes its settings), or off.</summary>
internal abstract record AutoscaleChange
{
    public sealed record TurnOn(AutoscaleSettings Settings) : AutoscaleChange;

    public sealed record TurnOff : AutoscaleChange;
}

/// <summary>Deletes a topic: its metadata rows and every partition's files.</summary>
internal sealed record DeleteTopic(string Name);

/// <summary>
/// Splits an active partition at <paramref name="SplitPoints"/> (1 to 3 points: 2 to 4 children); without points, into two
/// halves of equal width. Child i owns [p(i-1), p(i) - 1], so each point is the first hash of a child.
/// </summary>
internal sealed record SplitPartition(string Topic, Guid PartitionId, IReadOnlyList<ulong>? SplitPoints = null);

/// <summary>Merges two adjacent active partitions into one.</summary>
internal sealed record MergePartitions(string Topic, Guid FirstId, Guid SecondId);

/// <summary>The partitions a split or merge sealed (with their final end offsets) and the ones it created.</summary>
internal sealed record Repartitioned(IReadOnlyList<PartitionInfo> Sealed, IReadOnlyList<PartitionInfo> Created);

internal sealed record TopicDeleted(Guid Id, string Name);

/// <summary>
/// The topic commands. Each validates like any command and returns a typed error for an expected failure. Saves go
/// through the change log, so the caller's scope needs an actor. Internal to the module for now (no Contracts type, no HTTP).
/// </summary>
/// <remarks>
/// A split or merge holds the topic's structure lock and runs in this order: seal the parents in memory (appends to them are
/// refused from that moment, so their end offsets are final), open the children's empty logs, record the seals, children
/// and lineage in one transaction, then publish the new layout and routing map. If recording fails, the seals are undone
/// and the children's directories deleted. Producers that met a seal route again to the new map.
/// </remarks>
internal sealed class TopicCommands(MessagingDbContext db, MessageBroker broker, TimeProvider time)
{
    /// <summary>The most children one split creates.</summary>
    public const int MaxSplitWays = 4;

    public async Task<Result<TopicDefinition, TopicError>> HandleAsync(CreateTopic command, CancellationToken cancellationToken = default)
    {
        if (TopicNames.IsReserved(command.Name))
            return Reserved<TopicDefinition>(command.Name);
        if (await db.Topics.AsNoTracking().AnyAsync(t => t.Name == command.Name, cancellationToken))
            return Fail<TopicDefinition>(TopicErrorCode.TopicExists, $"Topic '{command.Name}' already exists.");

        var staged = Stage(command);
        if (staged.IsFailure)
            return staged;

        try
        {
            await db.SaveChangesAsync(cancellationToken);
        }
        catch (DbUpdateException)
        {
            // Another writer created the same name between the check and the save: the unique index refused this one.
            db.ChangeTracker.Clear();
            if (await db.Topics.AsNoTracking().AnyAsync(t => t.Name == command.Name, cancellationToken))
                return Fail<TopicDefinition>(TopicErrorCode.TopicExists, $"Topic '{command.Name}' already exists.");
            throw;
        }

        return staged;
    }

    /// <summary>
    /// Validates a new topic and adds its rows to the context without saving, so an internal caller (an exchange or a queue)
    /// saves them in the same transaction as its own rows. Reserved names are allowed here; the caller checks that the name
    /// is free.
    /// </summary>
    internal Result<TopicDefinition, TopicError> Stage(CreateTopic command)
    {
        var config = command.Config ?? LogConfig.Default;
        var bounds = command.Bounds ?? PartitionBounds.Default;
        if (!TopicNames.IsValid(command.Name))
            return Fail<TopicDefinition>(TopicErrorCode.InvalidName, $"'{command.Name}' is not a valid topic name: use 1 to {TopicNames.MaxLength} characters from a-z, A-Z, 0-9, '.', '_' and '-'.");
        if (Problems(config.Validate()) is { } configProblems)
            return Fail<TopicDefinition>(TopicErrorCode.InvalidConfig, configProblems);
        if (Problems(bounds.Validate()) is { } boundsProblems)
            return Fail<TopicDefinition>(TopicErrorCode.InvalidBounds, boundsProblems);
        if (command.Autoscale is not null && Problems(command.Autoscale.Validate()) is { } autoscaleProblems)
            return Fail<TopicDefinition>(TopicErrorCode.InvalidAutoscale, autoscaleProblems);
        if (!bounds.Allows(command.Partitions))
            return Fail<TopicDefinition>(TopicErrorCode.OutOfBounds, $"{command.Partitions} partitions is outside the topic's bounds ({bounds.MinActive} to {bounds.MaxActive}).");
        if (command.Ttl is { } ttl && TtlProblem(ttl) is { } ttlProblem)
            return Fail<TopicDefinition>(TopicErrorCode.InvalidTtl, ttlProblem);

        var topic = new Topic { Id = BrokerIds.New(time), Name = command.Name };
        var now = time.GetUtcNow().UtcDateTime;
        db.Topics.Add(topic);
        foreach (var row in TopicConfigRows.From(topic.Id, config))
            db.Add(row);
        db.TopicPartitionBounds.Add(new TopicPartitionBounds { TopicId = topic.Id, MinActive = bounds.MinActive, MaxActive = bounds.MaxActive });
        if (command.Autoscale is not null)
            db.TopicAutoscales.Add(AutoscaleRows.From(topic.Id, command.Autoscale));
        long? ttlMs = command.Ttl is { } t ? ToMs(t) : null;
        if (ttlMs is { } ms)
            db.TopicTtls.Add(new TopicTtl { TopicId = topic.Id, TtlMs = ms });
        foreach (var range in HashRange.Full.Divide(command.Partitions))
            db.Partitions.Add(new Partition { Id = BrokerIds.New(time), TopicId = topic.Id, HashStart = range.Start, HashEnd = range.End, CreatedAt = now });

        return Result<TopicDefinition, TopicError>.Success(new TopicDefinition(topic.Id, topic.Name, config, bounds, command.Autoscale, ttlMs));
    }

    public async Task<Result<TopicDefinition, TopicError>> HandleAsync(ChangeTopic command, CancellationToken cancellationToken = default)
    {
        if (TopicNames.IsReserved(command.Name))
            return Reserved<TopicDefinition>(command.Name);
        if (command.Config is not null && Problems(command.Config.Validate()) is { } configProblems)
            return Fail<TopicDefinition>(TopicErrorCode.InvalidConfig, configProblems);
        if (command.Bounds is not null && Problems(command.Bounds.Validate()) is { } boundsProblems)
            return Fail<TopicDefinition>(TopicErrorCode.InvalidBounds, boundsProblems);
        if (command.Autoscale is AutoscaleChange.TurnOn on && Problems(on.Settings.Validate()) is { } autoscaleProblems)
            return Fail<TopicDefinition>(TopicErrorCode.InvalidAutoscale, autoscaleProblems);
        if (command.Ttl is TtlChange.Set { Ttl: var newTtl } && TtlProblem(newTtl) is { } ttlProblem)
            return Fail<TopicDefinition>(TopicErrorCode.InvalidTtl, ttlProblem);

        var topic = await broker.GetTopicAsync(command.Name, cancellationToken);
        if (topic is null)
            return NotFound<TopicDefinition>(command.Name);

        using (await topic.LockStructureAsync(cancellationToken))
        {
            if (topic.IsClosed)
                return NotFound<TopicDefinition>(command.Name);
            var current = topic.Definition;
            if (command.Bounds is { } bounds && !bounds.Allows(topic.Layout.Active.Count))
                return Fail<TopicDefinition>(TopicErrorCode.OutOfBounds, $"Topic '{command.Name}' has {topic.Layout.Active.Count} active partitions, outside the new bounds ({bounds.MinActive} to {bounds.MaxActive}).");

            if (command.Config is { } config)
                await ReplaceConfigRowsAsync(current.Id, config, cancellationToken);
            if (command.Bounds is { } newBounds)
            {
                var row = await db.TopicPartitionBounds.Where(b => b.TopicId == current.Id).SingleAsync(cancellationToken);
                row.MinActive = newBounds.MinActive;
                row.MaxActive = newBounds.MaxActive;
            }

            var autoscale = current.Autoscale;
            if (command.Autoscale is not null)
            {
                var row = await db.TopicAutoscales.Where(a => a.TopicId == current.Id).SingleOrDefaultAsync(cancellationToken);
                switch (command.Autoscale)
                {
                    case AutoscaleChange.TurnOn turnOn when row is null:
                        db.TopicAutoscales.Add(AutoscaleRows.From(current.Id, turnOn.Settings));
                        autoscale = turnOn.Settings;
                        break;
                    case AutoscaleChange.TurnOn turnOn:
                        AutoscaleRows.Apply(row, turnOn.Settings);
                        autoscale = turnOn.Settings;
                        break;
                    case AutoscaleChange.TurnOff when row is not null:
                        db.TopicAutoscales.Remove(row);
                        autoscale = null;
                        break;
                    case AutoscaleChange.TurnOff:
                        autoscale = null;
                        break;
                }
            }

            var ttlMs = command.Ttl is null ? current.TtlMs : await ApplyTtlAsync(current.Id, command.Ttl, cancellationToken);
            await db.SaveChangesAsync(cancellationToken);
            var changed = current with { Config = command.Config ?? current.Config, Bounds = command.Bounds ?? current.Bounds, Autoscale = autoscale, TtlMs = ttlMs };
            topic.Apply(changed);
            return Result<TopicDefinition, TopicError>.Success(changed);
        }
    }

    /// <summary>MSG 7: adds, changes or removes the topic's TTL row (without saving); returns the TTL in force after it.</summary>
    internal async Task<long?> ApplyTtlAsync(Guid topicId, TtlChange change, CancellationToken cancellationToken)
    {
        var row = await db.TopicTtls.Where(t => t.TopicId == topicId).SingleOrDefaultAsync(cancellationToken);
        switch (change)
        {
            case TtlChange.Set set when row is null:
                db.TopicTtls.Add(new TopicTtl { TopicId = topicId, TtlMs = ToMs(set.Ttl) });
                return ToMs(set.Ttl);
            case TtlChange.Set set:
                row.TtlMs = ToMs(set.Ttl);
                return row.TtlMs;
            case TtlChange.Remove when row is not null:
                db.TopicTtls.Remove(row);
                return null;
            default:
                return null;
        }
    }

    /// <summary>Why a TTL is not valid (it must be a positive whole number of milliseconds); null when it is.</summary>
    internal static string? TtlProblem(TimeSpan ttl) =>
        ttl.Ticks % TimeSpan.TicksPerMillisecond != 0 || ttl <= TimeSpan.Zero
            ? $"A time to live must be a positive whole number of milliseconds; it is {ttl}."
            : null;

    internal static long ToMs(TimeSpan ttl) => ttl.Ticks / TimeSpan.TicksPerMillisecond;

    /// <summary>Updates the configuration row and adds, changes or removes its optional subtype rows to match <paramref name="config"/>.</summary>
    private async Task ReplaceConfigRowsAsync(Guid topicId, LogConfig config, CancellationToken cancellationToken)
    {
        var wanted = TopicConfigRows.From(topicId, config).ToList();
        var configRow = await db.TopicConfigs.Where(c => c.TopicId == topicId).SingleAsync(cancellationToken);
        db.Entry(configRow).CurrentValues.SetValues(wanted.OfType<TopicConfig>().Single());

        await ReplaceOptionalAsync(db.TopicRetentionBytes, topicId, wanted.OfType<TopicRetentionBytes>().SingleOrDefault(), cancellationToken);
        await ReplaceOptionalAsync(db.TopicFlushMessages, topicId, wanted.OfType<TopicFlushMessages>().SingleOrDefault(), cancellationToken);
        await ReplaceOptionalAsync(db.TopicFlushIntervals, topicId, wanted.OfType<TopicFlushInterval>().SingleOrDefault(), cancellationToken);
    }

    private async Task ReplaceOptionalAsync<T>(DbSet<T> set, Guid topicId, T? wanted, CancellationToken cancellationToken)
        where T : class
    {
        var existing = await set.Where(e => EF.Property<Guid>(e, "TopicId") == topicId).SingleOrDefaultAsync(cancellationToken);
        if (existing is null && wanted is not null)
            set.Add(wanted);
        else if (existing is not null && wanted is null)
            set.Remove(existing);
        else if (existing is not null && wanted is not null)
            db.Entry(existing).CurrentValues.SetValues(wanted);
    }

    public async Task<Result<TopicDeleted, TopicError>> HandleAsync(DeleteTopic command, CancellationToken cancellationToken = default)
    {
        if (TopicNames.IsReserved(command.Name))
            return Reserved<TopicDeleted>(command.Name);
        return await DeleteAsync(command.Name, cancellationToken);
    }

    /// <summary>
    /// Deletes a topic, reserved names included: its rows (through EF, so the change log records each one) and its files.
    /// For internal callers, which check their own rules first.
    /// </summary>
    internal async Task<Result<TopicDeleted, TopicError>> DeleteAsync(string name, CancellationToken cancellationToken = default)
    {
        var topic = await broker.GetTopicAsync(name, cancellationToken);
        if (topic is null)
            return NotFound<TopicDeleted>(name);

        using (await topic.LockStructureAsync(cancellationToken))
        {
            if (topic.IsClosed)
                return NotFound<TopicDeleted>(name);
            var id = topic.Id;
            await StageDeleteAsync(id, cancellationToken);
            await db.SaveChangesAsync(cancellationToken);

            broker.Remove(topic);
            return Result<TopicDeleted, TopicError>.Success(new TopicDeleted(id, name));
        }
    }

    /// <summary>Marks every row of the topic for deletion, without saving.</summary>
    internal async Task StageDeleteAsync(Guid id, CancellationToken cancellationToken)
    {
        // Every row is deleted through EF, not by a database cascade, so the change log records each one (rule 7).
        var partitions = await db.Partitions.Where(p => p.TopicId == id).ToListAsync(cancellationToken);
        var seals = await (from s in db.PartitionSeals join p in db.Partitions on s.PartitionId equals p.Id where p.TopicId == id select s).ToListAsync(cancellationToken);
        var lineage = await (from l in db.PartitionLineage join p in db.Partitions on l.ChildId equals p.Id where p.TopicId == id select l).ToListAsync(cancellationToken);
        db.SubscriptionRetryPolicies.RemoveRange(await db.SubscriptionRetryPolicies.Where(p => p.TopicId == id).ToListAsync(cancellationToken));
        db.GroupSubscriptions.RemoveRange(await db.GroupSubscriptions.Where(s => s.TopicId == id).ToListAsync(cancellationToken));
        db.PartitionLineage.RemoveRange(lineage);
        db.PartitionSeals.RemoveRange(seals);
        db.Partitions.RemoveRange(partitions);
        db.TopicAutoscales.RemoveRange(await db.TopicAutoscales.Where(a => a.TopicId == id).ToListAsync(cancellationToken));
        db.TopicTtls.RemoveRange(await db.TopicTtls.Where(t => t.TopicId == id).ToListAsync(cancellationToken));
        db.TopicPartitionBounds.RemoveRange(await db.TopicPartitionBounds.Where(b => b.TopicId == id).ToListAsync(cancellationToken));
        db.TopicRetentionBytes.RemoveRange(await db.TopicRetentionBytes.Where(r => r.TopicId == id).ToListAsync(cancellationToken));
        db.TopicFlushMessages.RemoveRange(await db.TopicFlushMessages.Where(f => f.TopicId == id).ToListAsync(cancellationToken));
        db.TopicFlushIntervals.RemoveRange(await db.TopicFlushIntervals.Where(f => f.TopicId == id).ToListAsync(cancellationToken));
        db.TopicConfigs.RemoveRange(await db.TopicConfigs.Where(c => c.TopicId == id).ToListAsync(cancellationToken));
        db.Topics.RemoveRange(await db.Topics.Where(t => t.Id == id).ToListAsync(cancellationToken));
    }

    public async Task<Result<Repartitioned, TopicError>> HandleAsync(SplitPartition command, CancellationToken cancellationToken = default)
    {
        var topic = await broker.GetTopicAsync(command.Topic, cancellationToken);
        if (topic is null)
            return NotFound<Repartitioned>(command.Topic);

        using (await topic.LockStructureAsync(cancellationToken))
        {
            if (topic.IsClosed)
                return NotFound<Repartitioned>(command.Topic);
            var layout = topic.Layout;
            if (layout.Find(command.PartitionId) is not { } parent)
                return Fail<Repartitioned>(TopicErrorCode.PartitionNotFound, $"Topic '{command.Topic}' has no partition {command.PartitionId}.");
            if (!parent.IsActive)
                return Fail<Repartitioned>(TopicErrorCode.PartitionNotActive, $"Partition {parent.Id} is sealed; only an active partition can be split.");

            var points = command.SplitPoints ?? (parent.Range.Width >= 2 ? parent.Range.EqualSplitPoints(2) : []);
            if (!parent.Range.CanSplitAt(points, MaxSplitWays - 1))
                return Fail<Repartitioned>(TopicErrorCode.InvalidSplitPoint, $"A split of {parent.Range} needs 1 to {MaxSplitWays - 1} strictly increasing points above {parent.Range.Start} and at most {parent.Range.End}.");

            var bounds = topic.Definition.Bounds;
            var after = layout.Active.Count + points.Count;
            if (after > bounds.MaxActive)
                return Fail<Repartitioned>(TopicErrorCode.OutOfBounds, $"Splitting into {points.Count + 1} would make {after} active partitions; topic '{command.Topic}' allows at most {bounds.MaxActive}.");

            var now = time.GetUtcNow().UtcDateTime;
            var children = parent.Range.SplitAt(points).Select(r => new PartitionInfo(BrokerIds.New(time), r, now, null, [parent.Id])).ToList();
            return Result<Repartitioned, TopicError>.Success(await RepartitionAsync(topic, [parent], children, now));
        }
    }

    public async Task<Result<Repartitioned, TopicError>> HandleAsync(MergePartitions command, CancellationToken cancellationToken = default)
    {
        var topic = await broker.GetTopicAsync(command.Topic, cancellationToken);
        if (topic is null)
            return NotFound<Repartitioned>(command.Topic);

        using (await topic.LockStructureAsync(cancellationToken))
        {
            if (topic.IsClosed)
                return NotFound<Repartitioned>(command.Topic);
            var layout = topic.Layout;
            var parents = new List<PartitionInfo>();
            foreach (var id in new[] { command.FirstId, command.SecondId })
            {
                if (layout.Find(id) is not { } partition)
                    return Fail<Repartitioned>(TopicErrorCode.PartitionNotFound, $"Topic '{command.Topic}' has no partition {id}.");
                if (!partition.IsActive)
                    return Fail<Repartitioned>(TopicErrorCode.PartitionNotActive, $"Partition {id} is sealed; only active partitions can be merged.");
                parents.Add(partition);
            }

            parents.Sort((a, b) => a.Range.Start.CompareTo(b.Range.Start));
            if (command.FirstId == command.SecondId || !parents[0].Range.IsFollowedBy(parents[1].Range))
                return Fail<Repartitioned>(TopicErrorCode.NotAdjacent, $"Partitions {command.FirstId} and {command.SecondId} are not adjacent: their hash ranges must meet.");

            var bounds = topic.Definition.Bounds;
            var after = layout.Active.Count - 1;
            if (after < bounds.MinActive)
                return Fail<Repartitioned>(TopicErrorCode.OutOfBounds, $"Merging would leave {after} active partitions; topic '{command.Topic}' needs at least {bounds.MinActive}.");

            var now = time.GetUtcNow().UtcDateTime;
            var child = new PartitionInfo(BrokerIds.New(time), parents[0].Range.Merge(parents[1].Range), now, null, [.. parents.Select(p => p.Id).Order()]);
            return Result<Repartitioned, TopicError>.Success(await RepartitionAsync(topic, parents, [child], now));
        }
    }

    private async Task<Repartitioned> RepartitionAsync(TopicLog topic, IReadOnlyList<PartitionInfo> parents, IReadOnlyList<PartitionInfo> children, DateTime now)
    {
        var seals = new Dictionary<Guid, PartitionSealInfo>();
        IReadOnlyList<PartitionHandle> prepared = [];
        try
        {
            foreach (var parent in parents)
                seals[parent.Id] = new PartitionSealInfo(now, topic.Seal(parent.Id));
            prepared = topic.Prepare(children);

            foreach (var (id, seal) in seals)
                db.PartitionSeals.Add(new PartitionSeal { PartitionId = id, SealedAt = seal.SealedAt, EndOffset = seal.EndOffset });
            foreach (var child in children)
            {
                db.Partitions.Add(new Partition { Id = child.Id, TopicId = topic.Id, HashStart = child.Range.Start, HashEnd = child.Range.End, CreatedAt = child.CreatedAt });
                foreach (var parent in child.Parents)
                    db.PartitionLineage.Add(new PartitionLineage { ChildId = child.Id, ParentId = parent });
            }

            // Not cancellable: once the parents are sealed, the outcome must be either recorded or undone, never unknown.
            await db.SaveChangesAsync(CancellationToken.None);
        }
        catch
        {
            db.ChangeTracker.Clear();
            topic.Abort(seals.Keys, prepared);
            throw;
        }

        topic.Complete(seals, prepared);
        return new Repartitioned([.. parents.Select(p => p with { Seal = seals[p.Id] })], children);
    }

    private static string? Problems(IReadOnlyList<string> problems) => problems.Count == 0 ? null : string.Join(" ", problems);

    private static Result<T, TopicError> Reserved<T>(string name) where T : notnull =>
        Fail<T>(TopicErrorCode.InvalidName, $"'{name}' starts with '{TopicNames.ReservedPrefix}', which is reserved for the broker's internal topics (exchange logs and queues).");

    private static Result<T, TopicError> NotFound<T>(string name) where T : notnull => Fail<T>(TopicErrorCode.TopicNotFound, $"No topic is named '{name}'.");

    private static Result<T, TopicError> Fail<T>(TopicErrorCode code, string message) where T : notnull => Result<T, TopicError>.Failure(new TopicError(code, message));
}
