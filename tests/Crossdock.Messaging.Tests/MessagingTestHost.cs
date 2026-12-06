using Crossdock.Infrastructure.ChangeLog;
using Crossdock.Messaging.Data;
using Microsoft.Data.Sqlite;
using Microsoft.EntityFrameworkCore;
using Microsoft.EntityFrameworkCore.Diagnostics;
using Microsoft.Extensions.Configuration;
using Microsoft.Extensions.DependencyInjection;
using Microsoft.Extensions.Hosting;
using Microsoft.Extensions.Logging;

namespace Crossdock.Messaging.Tests;

/// <summary>
/// The Messaging module wired as the app wires it (AddMessagingModule), against a migrated temporary SQLite file and a
/// temporary data directory. Optional extra interceptors (for example a SQL recorder) are added to every context.
/// </summary>
internal sealed class MessagingTestHost : IAsyncDisposable
{
    private readonly IHost _host;
    private readonly TempDirectory _dir;

    private MessagingTestHost(IHost host, TempDirectory dir)
    {
        _host = host;
        _dir = dir;
    }

    public string DatabasePath => Path.Combine(_dir.Path, "messaging-test.db");

    public string DataDirectory => _host.Services.GetRequiredService<MessagingStorage>().DataDirectory;

    public long CleanerOffsetMapBytes => _host.Services.GetRequiredService<MessagingStorage>().CleanerOffsetMapBytes;

    public string ContentRoot => _dir.Path;

    public string ConnectionString => new SqliteConnectionStringBuilder { DataSource = DatabasePath, Pooling = false }.ToString();

    public static async Task<MessagingTestHost> StartAsync(string? dataDirectory = null, params IInterceptor[] extraInterceptors)
    {
        var dir = new TempDirectory();
        var builder = Host.CreateApplicationBuilder(new HostApplicationBuilderSettings { ContentRootPath = dir.Path });
        builder.Logging.ClearProviders();
        var settings = new Dictionary<string, string?>
        {
            [$"ConnectionStrings:{MessagingModule.ConnectionStringName}"] = "Data Source=messaging-test.db;Pooling=False",
        };
        if (dataDirectory is not null)
            settings[MessagingModule.DataDirectoryKey] = dataDirectory;
        builder.Configuration.AddInMemoryCollection(settings);
        builder.Services.AddMessagingModule(builder.Configuration);
        if (extraInterceptors.Length > 0)
            builder.Services.ConfigureDbContext<MessagingDbContext>(options => options.AddInterceptors(extraInterceptors));

        var host = builder.Build();
        await host.StartAsync(); // runs the startup migration
        return new MessagingTestHost(host, dir);
    }

    /// <summary>A DI scope, like one request. Pass an actor to allow saving changes.</summary>
    public AsyncServiceScope Scope(string? actor = null)
    {
        var scope = _host.Services.CreateAsyncScope();
        if (actor is not null)
            scope.ServiceProvider.GetRequiredService<ActorContext>().Set(actor);
        return scope;
    }

    public async ValueTask DisposeAsync()
    {
        await _host.StopAsync();
        _host.Dispose();
        SqliteConnection.ClearAllPools();
        _dir.Dispose();
    }
}

internal static class ServiceScopeExtensions
{
    public static MessagingDbContext Db(this AsyncServiceScope scope) => scope.ServiceProvider.GetRequiredService<MessagingDbContext>();

    public static T Get<T>(this AsyncServiceScope scope) where T : notnull => scope.ServiceProvider.GetRequiredService<T>();
}
