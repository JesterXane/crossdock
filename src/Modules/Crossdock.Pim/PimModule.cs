using Crossdock.Pim.Contracts;
using Crossdock.Infrastructure.ChangeLog;
using Crossdock.Pim.Catalog;
using Crossdock.Pim.Data;
using Crossdock.Pim.Http;
using Crossdock.Pim.Startup;
using Microsoft.AspNetCore.Builder;
using Microsoft.AspNetCore.Routing;
using Microsoft.Data.Sqlite;
using Microsoft.EntityFrameworkCore;
using Microsoft.Extensions.Configuration;
using Microsoft.Extensions.DependencyInjection;
using Microsoft.Extensions.Hosting;

namespace Crossdock.Pim;

/// <summary>The PIM module's entry points. The host calls only these two methods.</summary>
public static class PimModule
{
    public const string ConnectionStringName = "Crossdock";

    /// <summary>Registers the PIM database, the item catalog and the startup migration.</summary>
    public static IServiceCollection AddPimModule(this IServiceCollection services, IConfiguration configuration)
    {
        services.AddChangeLog();

        services.AddDbContext<PimDbContext>((sp, options) =>
        {
            // Read when the first context is created, so test hosts can override the setting.
            var connectionString = configuration.GetConnectionString(ConnectionStringName)
                ?? throw new InvalidOperationException($"ConnectionStrings:{ConnectionStringName} is not set.");
            var contentRoot = sp.GetRequiredService<IHostEnvironment>().ContentRootPath;

            options
                .UseSqlite(ResolveDataSource(connectionString, contentRoot), sqlite => sqlite.MigrationsHistoryTable(PimDbContext.MigrationsHistoryTable))
                .AddInterceptors(sp.GetRequiredService<ChangeLogInterceptor>());
        });

        services.AddScoped<IItemCatalog, ItemCatalog>();
        // The HTTP API's v1 JSON writes ItemId as a bare UUID, as before ARCH 2 (decision 44).
        services.ConfigureHttpJsonOptions(o => o.SerializerOptions.Converters.Add(new ItemIdJsonConverter()));
        services.AddHostedService<PimDatabaseMigrator>();
        return services;
    }

    /// <summary>Maps the PIM HTTP API under /api/pim/v1.</summary>
    public static IEndpointRouteBuilder MapPimEndpoints(this IEndpointRouteBuilder endpoints)
    {
        PimEndpoints.Map(endpoints);
        return endpoints;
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
