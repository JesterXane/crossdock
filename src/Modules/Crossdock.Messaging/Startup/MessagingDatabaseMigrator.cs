using Crossdock.Infrastructure.ChangeLog;
using Crossdock.Messaging.Data;
using Microsoft.EntityFrameworkCore;
using Microsoft.Extensions.DependencyInjection;
using Microsoft.Extensions.Hosting;
using Microsoft.Extensions.Logging;

namespace Crossdock.Messaging.Startup;

/// <summary>
/// Applies the Messaging migrations and creates the log data directory when the app starts. Hosted services start before
/// the web server, so both exist before the first request.
/// </summary>
internal sealed partial class MessagingDatabaseMigrator(
    IServiceScopeFactory scopeFactory, MessagingStorage storage, ILogger<MessagingDatabaseMigrator> logger) : IHostedService
{
    public async Task StartAsync(CancellationToken cancellationToken)
    {
        await using var scope = scopeFactory.CreateAsyncScope();
        scope.ServiceProvider.GetRequiredService<ActorContext>().Set(SystemActors.Startup);
        var db = scope.ServiceProvider.GetRequiredService<MessagingDbContext>();

        await db.Database.MigrateAsync(cancellationToken);
        Directory.CreateDirectory(storage.DataDirectory);
        LogMigrated(logger, storage.DataDirectory);
    }

    public Task StopAsync(CancellationToken cancellationToken) => Task.CompletedTask;

    [LoggerMessage(Level = LogLevel.Information, Message = "Messaging database is up to date; logs are stored in {DataDirectory}.")]
    private static partial void LogMigrated(ILogger logger, string dataDirectory);
}
