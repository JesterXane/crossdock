using Crossdock.Infrastructure.Normalization;
using Microsoft.EntityFrameworkCore;

namespace Crossdock.Infrastructure.ChangeLog;

/// <summary>Maps the change-log tables into a module's DbContext, with the module's table prefix (for example "pim_").</summary>
public static class ChangeLogModel
{
    public static readonly IReadOnlySet<Type> EntityTypes = new HashSet<Type>
    {
        typeof(ChangeSet), typeof(Change), typeof(ChangeKey), typeof(ChangeColumn), typeof(ChangeOldValue), typeof(ChangeNewValue),
    };

    public static bool IsChangeLogEntity(Type clrType) => EntityTypes.Contains(clrType);

    public static ModelBuilder ApplyChangeLog(this ModelBuilder modelBuilder, string tablePrefix)
    {
        ArgumentException.ThrowIfNullOrWhiteSpace(tablePrefix);

        modelBuilder.Entity<ChangeSet>(b =>
        {
            b.ToTable(tablePrefix + "change_sets");
            b.HasKey(e => e.Id);
            b.Property(e => e.Id).ValueGeneratedNever();
            b.HasFunctionalDependency(e => e.Id, e => new { e.Actor, e.OccurredAtUtc, e.CorrelationId });
        });

        modelBuilder.Entity<Change>(b =>
        {
            b.ToTable(tablePrefix + "changes", t => t.HasCheckConstraint(
                $"CK_{tablePrefix}changes_Operation",
                $"\"Operation\" IN ('{ChangeOperations.Insert}', '{ChangeOperations.Update}', '{ChangeOperations.Delete}')"));
            b.HasKey(e => new { e.ChangeSetId, e.Seq });
            b.Property(e => e.Seq).ValueGeneratedNever();
            b.Property(e => e.Operation).HasMaxLength(1);
            b.HasOne<ChangeSet>().WithMany().HasForeignKey(e => e.ChangeSetId).OnDelete(DeleteBehavior.Cascade);
            b.HasFunctionalDependency(e => new { e.ChangeSetId, e.Seq }, e => new { e.TableName, e.Operation });
        });

        modelBuilder.Entity<ChangeKey>(b =>
        {
            b.ToTable(tablePrefix + "change_keys");
            b.HasKey(e => new { e.ChangeSetId, e.Seq, e.KeyColumn });
            b.HasOne<Change>().WithMany().HasForeignKey(e => new { e.ChangeSetId, e.Seq }).OnDelete(DeleteBehavior.Cascade);
            b.HasFunctionalDependency(e => new { e.ChangeSetId, e.Seq, e.KeyColumn }, e => e.KeyValue);
        });

        modelBuilder.Entity<ChangeColumn>(b =>
        {
            b.ToTable(tablePrefix + "change_columns");
            b.HasKey(e => new { e.ChangeSetId, e.Seq, e.Column });
            b.HasOne<Change>().WithMany().HasForeignKey(e => new { e.ChangeSetId, e.Seq }).OnDelete(DeleteBehavior.Cascade);
        });

        modelBuilder.Entity<ChangeOldValue>(b =>
        {
            b.ToTable(tablePrefix + "change_old_values");
            b.HasKey(e => new { e.ChangeSetId, e.Seq, e.Column });
            b.HasOne<ChangeColumn>().WithMany().HasForeignKey(e => new { e.ChangeSetId, e.Seq, e.Column }).OnDelete(DeleteBehavior.Cascade);
            b.HasFunctionalDependency(e => new { e.ChangeSetId, e.Seq, e.Column }, e => e.OldValue);
        });

        modelBuilder.Entity<ChangeNewValue>(b =>
        {
            b.ToTable(tablePrefix + "change_new_values");
            b.HasKey(e => new { e.ChangeSetId, e.Seq, e.Column });
            b.HasOne<ChangeColumn>().WithMany().HasForeignKey(e => new { e.ChangeSetId, e.Seq, e.Column }).OnDelete(DeleteBehavior.Cascade);
            b.HasFunctionalDependency(e => new { e.ChangeSetId, e.Seq, e.Column }, e => e.NewValue);
        });

        return modelBuilder;
    }
}
