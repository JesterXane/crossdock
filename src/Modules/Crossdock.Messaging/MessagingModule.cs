using System.Globalization;
using Crossdock.Infrastructure.ChangeLog;
using Crossdock.Messaging.Autoscaling;
using Crossdock.Messaging.Broker;
using Crossdock.Messaging.Data;
using Crossdock.Messaging.Exchanges;
using Crossdock.Messaging.Groups;
using Crossdock.Messaging.Groups.DeadLetters;
using Crossdock.Messaging.Groups.Offsets;
using Crossdock.Messaging.Groups.Replay;
using Crossdock.Messaging.Groups.Retries;
using Crossdock.Messaging.Groups.Shadows;
using Crossdock.Messaging.Startup;
using Crossdock.Messaging.Storage;
using Crossdock.Messaging.Topics;
using Microsoft.Data.Sqlite;
using Microsoft.EntityFrameworkCore;
using Microsoft.Extensions.Configuration;
using Microsoft.Extensions.DependencyInjection;
using Microsoft.Extensions.DependencyInjection.Extensions;
using Microsoft.Extensions.Hosting;

namespace Crossdock.Messaging;

/// <summary>The Messaging module's entry point. The host calls only this method; the module has no HTTP endpoints yet.</summary>
public static class MessagingModule
{
    public const string ConnectionStringName = "Crossdock";

    /// <summary>Where partition logs are stored. A relative path is resolved against the content root.</summary>
    public const string DataDirectoryKey = "Messaging:DataDirectory";

    public const string DefaultDataDirectory = "data/messaging";

    /// <summary>The compaction memory budget of the broker, in bytes: the size of the log cleaner's offset map.</summary>
    public const string CleanerOffsetMapBytesKey = "Messaging:Cleaner:OffsetMapBytes";

    /// <summary>
    /// Registers the messaging database (topic and exchange metadata), the topic registry and commands, the broker (topics,
    /// partitions, producers and readers), the exchange broker and commands (routing, store-once delivery, queues), the log
    /// storage location, the startup migration, the exchange startup recovery, consumer groups (commands, the coordinator, the
    /// <c>__consumer_offsets</c> store and the lag signal), replay and shadows (MSG 6: rewinds, result sinks, shadow commands and
    /// promotion), and three hosted services: the log cleaner (with consumed retention
    /// for queues and the exchange logs' retention hold), the partition auto-scaler and the group coordinator's maintenance.
    /// </summary>
    public static IServiceCollection AddMessagingModule(this IServiceCollection services, IConfiguration configuration)
    {
        services.AddChangeLog();

        services.AddDbContext<MessagingDbContext>((sp, options) =>
        {
            // Read when the first context is created, so test hosts can override the setting.
            var connectionString = configuration.GetConnectionString(ConnectionStringName)
                ?? throw new InvalidOperationException($"ConnectionStrings:{ConnectionStringName} is not set.");
            var contentRoot = sp.GetRequiredService<IHostEnvironment>().ContentRootPath;

            options
                .UseSqlite(ResolveDataSource(connectionString, contentRoot), sqlite => sqlite.MigrationsHistoryTable(MessagingDbContext.MigrationsHistoryTable))
                .AddInterceptors(sp.GetRequiredService<ChangeLogInterceptor>());
        });

        services.AddSingleton(sp => new MessagingStorage(
            ResolveDataDirectory(configuration[DataDirectoryKey], sp.GetRequiredService<IHostEnvironment>().ContentRootPath),
            ResolveCleanerOffsetMapBytes(configuration[CleanerOffsetMapBytesKey])));
        services.TryAddSingleton(TimeProvider.System);
        services.AddSingleton(sp =>
        {
            var storage = sp.GetRequiredService<MessagingStorage>();
            return new LogCleaner(LogCleanerService.Interval, storage.CleanerOffsetMapBytes, sp.GetRequiredService<TimeProvider>());
        });
        services.AddSingleton<MessageBroker>();
        services.AddScoped<TopicRegistry>();
        services.AddScoped<TopicCommands>();
        services.AddSingleton<ExchangeBroker>();
        services.AddScoped<ExchangeRegistry>();
        services.AddScoped<ExchangeCommands>();
        services.AddScoped<GroupRegistry>();
        services.AddScoped<GroupCommands>();
        services.AddSingleton<OffsetsStore>();
        services.TryAddSingleton<IRetryJitter, SharedRandomJitter>();
        services.AddSingleton<DeadLetterQueues>();
        services.AddSingleton<DeadLetterAuditSink>();
        services.AddScoped<DeadLetterAudit>();
        services.AddScoped<DeadLetterCommands>();
        services.TryAddSingleton<IReplayProbe, NoReplayProbe>();
        services.AddSingleton<ResultSinks>();
        services.AddScoped<GroupActionAudit>();
        services.AddScoped<ReplayCommands>();
        services.AddScoped<PromotionStep>();
        services.AddScoped<ShadowCommands>();
        services.AddSingleton<GroupCoordinator>();
        services.AddSingleton<IAutoscaleSignal, WriteBytesSignal>();
        services.AddSingleton<IAutoscaleSignal, WriteMessagesSignal>();
        services.AddSingleton<ConsumerLagSignal>();
        services.AddSingleton<IAutoscaleSignal>(sp => sp.GetRequiredService<ConsumerLagSignal>());
        services.AddSingleton<PartitionAutoscaler>();
        services.AddSingleton<IPartitionPreSplitter>(sp => sp.GetRequiredService<PartitionAutoscaler>());
        services.AddSingleton<LogCleanerService>();

        // Hosted services start in this order: the migration first, so the tables exist before anything reads them.
        services.AddHostedService<MessagingDatabaseMigrator>();
        services.AddHostedService<ExchangeStartupService>();
        services.AddHostedService(sp => sp.GetRequiredService<LogCleanerService>());
        services.AddHostedService<AutoscalerService>();
        services.AddHostedService<GroupCoordinatorService>();
        return services;
    }

    /// <summary>The data directory as an absolute path: the configured one (or the default) resolved against the content root.</summary>
    internal static string ResolveDataDirectory(string? configured, string contentRoot)
    {
        var path = string.IsNullOrWhiteSpace(configured) ? DefaultDataDirectory : configured;
        return Path.GetFullPath(Path.IsPathRooted(path) ? path : Path.Combine(contentRoot, path));
    }

    /// <summary>The configured compaction memory budget, or 128 MiB when it is not set.</summary>
    internal static long ResolveCleanerOffsetMapBytes(string? configured)
    {
        if (string.IsNullOrWhiteSpace(configured))
            return LogCleaner.DefaultOffsetMapBytes;
        if (!long.TryParse(configured, NumberStyles.None, CultureInfo.InvariantCulture, out var bytes)
            || bytes < OffsetMap.MinBytes || bytes > OffsetMap.MaxBytes)
        {
            throw new InvalidOperationException(
                $"{CleanerOffsetMapBytesKey} must be a whole number of bytes from {OffsetMap.MinBytes} to {OffsetMap.MaxBytes}; it is '{configured}'.");
        }

        return bytes;
    }

    /// <summary>A relative SQLite file path is resolved against the content root, not the working directory.</summary>
    internal static string ResolveDataSource(string connectionString, string contentRoot)
    {
        var builder = new SqliteConnectionStringBuilder(connectionString);
        var dataSource = builder.DataSource;
        if (!string.IsNullOrEmpty(dataSource)
            && dataSource != ":memory:"
            && builder.Mode != SqliteOpenMode.Memory
            && !Path.IsPathRooted(dataSource))
        {
            builder.DataSource = Path.GetFullPath(Path.Combine(contentRoot, dataSource));
        }

        return builder.ToString();
    }
}

/// <summary>Where the module keeps its partition logs on disk, and how much memory the log cleaner may use for compaction.</summary>
internal sealed record MessagingStorage(string DataDirectory, long CleanerOffsetMapBytes);
