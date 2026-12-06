using Microsoft.EntityFrameworkCore;
using Microsoft.EntityFrameworkCore.Infrastructure;

namespace Crossdock.Infrastructure.ChangeLog;

/// <summary>
/// Base class for every module DbContext. It maps the change-log tables with the module's prefix and refuses to save
/// when the <see cref="ChangeLogInterceptor"/> is not registered, so change tracking cannot be switched off by accident.
/// </summary>
public abstract class ChangeLoggedDbContext(DbContextOptions options) : DbContext(options)
{
    /// <summary>The module's table prefix, for example "pim_".</summary>
    public abstract string TablePrefix { get; }

    public override int SaveChanges(bool acceptAllChangesOnSuccess)
    {
        EnsureChangeLogEnabled();
        return base.SaveChanges(acceptAllChangesOnSuccess);
    }

    public override Task<int> SaveChangesAsync(bool acceptAllChangesOnSuccess, CancellationToken cancellationToken = default)
    {
        EnsureChangeLogEnabled();
        return base.SaveChangesAsync(acceptAllChangesOnSuccess, cancellationToken);
    }

    protected override void OnModelCreating(ModelBuilder modelBuilder)
    {
        base.OnModelCreating(modelBuilder);
        modelBuilder.ApplyChangeLog(TablePrefix);
    }

    private void EnsureChangeLogEnabled()
    {
        var interceptors = this.GetService<IDbContextOptions>().FindExtension<CoreOptionsExtension>()?.Interceptors;
        if (interceptors is null || !interceptors.OfType<ChangeLogInterceptor>().Any())
            throw new InvalidOperationException(
                $"{GetType().Name} has no {nameof(ChangeLogInterceptor)}. Every module DbContext must log its changes (rule 7).");
    }
}
