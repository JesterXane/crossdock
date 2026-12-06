using System.Runtime.CompilerServices;
using Microsoft.EntityFrameworkCore;
using Microsoft.EntityFrameworkCore.ChangeTracking;
using Microsoft.EntityFrameworkCore.Diagnostics;
using Microsoft.EntityFrameworkCore.Metadata;

namespace Crossdock.Infrastructure.ChangeLog;

/// <summary>
/// Writes every insert, update and delete to the change-log tables (rule 7).
/// The log rows are added to the same SaveChanges call, so they commit or roll back with the data.
/// </summary>
public sealed class ChangeLogInterceptor(IActorContext actorContext, TimeProvider timeProvider) : SaveChangesInterceptor
{
    // Log entities added by a SaveChanges that is still running, per context. Removed from the tracker when it ends.
    private readonly ConditionalWeakTable<DbContext, List<object>> _pending = [];

    public override InterceptionResult<int> SavingChanges(DbContextEventData eventData, InterceptionResult<int> result)
    {
        Capture(eventData.Context);
        return result;
    }

    public override ValueTask<InterceptionResult<int>> SavingChangesAsync(
        DbContextEventData eventData, InterceptionResult<int> result, CancellationToken cancellationToken = default)
    {
        Capture(eventData.Context);
        return ValueTask.FromResult(result);
    }

    public override int SavedChanges(SaveChangesCompletedEventData eventData, int result)
    {
        Release(eventData.Context);
        return result;
    }

    public override ValueTask<int> SavedChangesAsync(SaveChangesCompletedEventData eventData, int result, CancellationToken cancellationToken = default)
    {
        Release(eventData.Context);
        return ValueTask.FromResult(result);
    }

    public override void SaveChangesFailed(DbContextErrorEventData eventData) => Release(eventData.Context);

    public override Task SaveChangesFailedAsync(DbContextErrorEventData eventData, CancellationToken cancellationToken = default)
    {
        Release(eventData.Context);
        return Task.CompletedTask;
    }

    public override void SaveChangesCanceled(DbContextEventData eventData) => Release(eventData.Context);

    public override Task SaveChangesCanceledAsync(DbContextEventData eventData, CancellationToken cancellationToken = default)
    {
        Release(eventData.Context);
        return Task.CompletedTask;
    }

    private void Capture(DbContext? context)
    {
        if (context is null)
            return;

        context.ChangeTracker.DetectChanges();
        var entries = context.ChangeTracker.Entries()
            .Where(e => e.State is EntityState.Added or EntityState.Modified or EntityState.Deleted)
            .Where(e => !ChangeLogModel.IsChangeLogEntity(e.Metadata.ClrType))
            .ToList();
        if (entries.Count == 0)
            return;

        var actor = actorContext.Actor;
        if (string.IsNullOrWhiteSpace(actor))
            throw new InvalidOperationException(
                "Changes cannot be saved without an actor. Set the actor on the scope's ActorContext before calling SaveChanges.");

        var changeSet = new ChangeSet
        {
            Id = Guid.CreateVersion7(),
            Actor = actor,
            OccurredAtUtc = timeProvider.GetUtcNow().UtcDateTime,
            CorrelationId = actorContext.CorrelationId,
        };

        var builder = new ChangeLogBuilder(changeSet);
        foreach (var entry in entries)
            Record(builder, entry);

        var pending = builder.Entities.ToList();
        context.AddRange(pending);
        _pending.AddOrUpdate(context, pending);
    }

    private void Release(DbContext? context)
    {
        if (context is null || !_pending.TryGetValue(context, out var pending))
            return;

        // Detach the log rows: after a failure they must not be saved again on a retry; after success they are not needed.
        foreach (var entity in pending)
            context.Entry(entity).State = EntityState.Detached;
        _pending.Remove(context);
    }

    private static void Record(ChangeLogBuilder builder, EntityEntry entry)
    {
        var entityType = entry.Metadata;
        var table = StoreObjectIdentifier.Create(entityType, StoreObjectType.Table)
            ?? throw new InvalidOperationException($"Entity type {entityType.DisplayName()} is not mapped to a table.");

        var operation = entry.State switch
        {
            EntityState.Added => ChangeOperations.Insert,
            EntityState.Modified => ChangeOperations.Update,
            _ => ChangeOperations.Delete,
        };

        var keys = entityType.FindPrimaryKey()!.Properties
            .Select(p => (Column(p, table), ChangeValueFormatter.Format(entry.Property(p.Name).OriginalValue)!));

        var columns = new List<(string Column, string? Old, string? New)>();
        foreach (var property in entry.Properties)
        {
            var column = Column(property.Metadata, table);
            switch (operation)
            {
                case ChangeOperations.Insert:
                    columns.Add((column, null, ChangeValueFormatter.Format(property.CurrentValue)));
                    break;
                case ChangeOperations.Delete:
                    columns.Add((column, ChangeValueFormatter.Format(property.OriginalValue), null));
                    break;
                default:
                    if (property.IsModified && !Equals(property.OriginalValue, property.CurrentValue))
                        columns.Add((column, ChangeValueFormatter.Format(property.OriginalValue), ChangeValueFormatter.Format(property.CurrentValue)));
                    break;
            }
        }

        builder.Add(table.Name, operation, keys, columns);
    }

    private static string Column(IProperty property, StoreObjectIdentifier table) =>
        property.GetColumnName(table) ?? throw new InvalidOperationException($"Property {property.Name} is not mapped to {table.Name}.");
}
