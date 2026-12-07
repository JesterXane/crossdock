using Crossdock.Infrastructure.ChangeLog;
using Crossdock.Messaging.Data;
using Crossdock.Messaging.Groups;
using Crossdock.Messaging.Groups.Retries;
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
        var backfilled = await BackfillRetryPoliciesAsync(db, cancellationToken);
        if (backfilled > 0)
            LogBackfilled(logger, backfilled);
        Directory.CreateDirectory(storage.DataDirectory);
        LogMigrated(logger, storage.DataDirectory);
    }

    /// <summary>
    /// Every subscription has a retry policy (MSG 5). Subscriptions made before the policy table existed get the approved
    /// defaults, through EF, so the change log records each row (rule 7; rule 6 keeps SQL out of the migration). Idempotent:
    /// once every subscription has a row, it adds nothing.
    /// </summary>
    internal static async Task<int> BackfillRetryPoliciesAsync(MessagingDbContext db, CancellationToken cancellationToken = default)
    {
        var missing = await db.GroupSubscriptions.AsNoTracking()
            .Where(s => !db.SubscriptionRetryPolicies.Any(p => p.GroupId == s.GroupId && p.TopicId == s.TopicId))
            .ToListAsync(cancellationToken);
        foreach (var subscription in missing)
            db.SubscriptionRetryPolicies.Add(RetryPolicyRows.From(subscription.GroupId, subscription.TopicId, RetryPolicy.Default));
        if (missing.Count > 0)
            await db.SaveChangesAsync(cancellationToken);
        return missing.Count;
    }

    public Task StopAsync(CancellationToken cancellationToken) => Task.CompletedTask;

    [LoggerMessage(Level = LogLevel.Information, Message = "Gave {Count} subscriptions the default retry policy.")]
    private static partial void LogBackfilled(ILogger logger, int count);

    [LoggerMessage(Level = LogLevel.Information, Message = "Messaging database is up to date; logs are stored in {DataDirectory}.")]
    private static partial void LogMigrated(ILogger logger, string dataDirectory);
}
