using Crossdock.Infrastructure.ChangeLog;
using Crossdock.Pim.Data;
using Microsoft.Data.Sqlite;
using Microsoft.EntityFrameworkCore;
using Microsoft.EntityFrameworkCore.Diagnostics;
using Microsoft.Extensions.Configuration;
using Microsoft.Extensions.DependencyInjection;
using Microsoft.Extensions.Hosting;
using Microsoft.Extensions.Logging;

namespace Crossdock.Pim.Tests;

/// <summary>
/// The PIM module wired as the app wires it (AddPimModule), against a migrated temporary SQLite file.
/// Optional extra interceptors (for example a SQL recorder) are added to every context.
/// </summary>
internal sealed class PimTestHost : IAsyncDisposable
{
    private readonly IHost _host;

    private PimTestHost(IHost host, string filePath)
    {
        _host = host;
        FilePath = filePath;
    }

    public string FilePath { get; }

    public string ConnectionString => new SqliteConnectionStringBuilder { DataSource = FilePath, Pooling = false }.ToString();

    public static async Task<PimTestHost> StartAsync(params IInterceptor[] extraInterceptors)
    {
        var filePath = TempDatabase.NewPath();
        var builder = Host.CreateApplicationBuilder();
        builder.Logging.ClearProviders();
        builder.Configuration.AddInMemoryCollection(new Dictionary<string, string?>
        {
            [$"ConnectionStrings:{PimModule.ConnectionStringName}"] = $"Data Source={filePath};Pooling=False",
        });
        builder.Services.AddPimModule(builder.Configuration);
        if (extraInterceptors.Length > 0)
        {
            builder.Services.ConfigureDbContext<PimDbContext>(options => options.AddInterceptors(extraInterceptors));
        }

        var host = builder.Build();
        await host.StartAsync(); // runs the startup migration
        return new PimTestHost(host, filePath);
    }

    /// <summary>A DI scope, like one request. Pass an actor to allow saving changes.</summary>
    public AsyncServiceScope Scope(string? actor = null, string? correlationId = null)
    {
        var scope = _host.Services.CreateAsyncScope();
        if (actor is not null)
            scope.ServiceProvider.GetRequiredService<ActorContext>().Set(actor, correlationId);
        return scope;
    }

    public async ValueTask DisposeAsync()
    {
        await _host.StopAsync();
        _host.Dispose();
        TempDatabase.Delete(FilePath);
    }
}

internal static class TempDatabase
{
    public static string NewPath() => Path.Combine(Path.GetTempPath(), $"crossdock-pim-test-{Guid.NewGuid():N}.db");

    public static void Delete(string filePath)
    {
        SqliteConnection.ClearAllPools();
        foreach (var path in new[] { filePath, filePath + "-wal", filePath + "-shm", filePath + "-journal" })
        {
            try
            {
                File.Delete(path);
            }
            catch (IOException)
            {
                // Best effort: the file is in the temp folder.
            }
        }
    }
}

internal static class ServiceScopeExtensions
{
    public static PimDbContext Db(this AsyncServiceScope scope) => scope.ServiceProvider.GetRequiredService<PimDbContext>();

    public static T Get<T>(this AsyncServiceScope scope) where T : notnull => scope.ServiceProvider.GetRequiredService<T>();
}
