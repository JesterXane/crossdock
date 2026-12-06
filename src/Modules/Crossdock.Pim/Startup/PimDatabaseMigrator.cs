using Crossdock.Infrastructure.ChangeLog;
using Crossdock.Pim.Data;
using Microsoft.EntityFrameworkCore;
using Microsoft.Extensions.DependencyInjection;
using Microsoft.Extensions.Hosting;
using Microsoft.Extensions.Logging;

namespace Crossdock.Pim.Startup;

/// <summary>
/// Applies the PIM migrations when the app starts. Hosted services start before the web server,
/// so the database and its seed data exist before the first request.
/// </summary>
internal sealed partial class PimDatabaseMigrator(IServiceScopeFactory scopeFactory, ILogger<PimDatabaseMigrator> logger) : IHostedService
{
    public async Task StartAsync(CancellationToken cancellationToken)
    {
        await using var scope = scopeFactory.CreateAsyncScope();
        scope.ServiceProvider.GetRequiredService<ActorContext>().Set(SystemActors.Startup);
        var db = scope.ServiceProvider.GetRequiredService<PimDbContext>();

        await db.Database.MigrateAsync(cancellationToken);
        LogMigrated(logger);
    }

    public Task StopAsync(CancellationToken cancellationToken) => Task.CompletedTask;

    [LoggerMessage(Level = LogLevel.Information, Message = "PIM database is up to date.")]
    private static partial void LogMigrated(ILogger logger);
}
