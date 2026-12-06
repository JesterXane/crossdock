using System.Reflection;
using Crossdock.Infrastructure.ChangeLog;
using Microsoft.Data.Sqlite;
using Microsoft.EntityFrameworkCore;
using Microsoft.EntityFrameworkCore.Infrastructure;
using Microsoft.EntityFrameworkCore.Metadata;

namespace Crossdock.Tests;

/// <summary>
/// Finds every DbContext in every module (each project under src/Modules), so the global rule tests cover modules
/// added later without changes here.
/// </summary>
internal static class ModuleDbContexts
{
    public static IReadOnlyList<Type> All { get; } = Discover();

    public static TheoryData<string> Names => [.. All.Select(t => t.FullName!)];

    public static Type Find(string fullName) => All.Single(t => t.FullName == fullName);

    /// <summary>Creates the context on SQLite. Without a connection string it uses a file that is never opened.</summary>
    /// <remarks>A module's migrations history table is its prefix + "__EFMigrationsHistory", for example pim___EFMigrationsHistory.</remarks>
    public static DbContext Create(Type contextType, string? connectionString = null)
    {
        var probe = Build(contextType, connectionString, historyTable: null);
        if (probe is not ChangeLoggedDbContext logged)
            return probe;

        var historyTable = logged.TablePrefix + "__EFMigrationsHistory";
        probe.Dispose();
        return Build(contextType, connectionString, historyTable);
    }

    private static DbContext Build(Type contextType, string? connectionString, string? historyTable)
    {
        var builder = (DbContextOptionsBuilder)Activator.CreateInstance(typeof(DbContextOptionsBuilder<>).MakeGenericType(contextType))!;
        builder.UseSqlite(connectionString ?? "Data Source=unused.db", sqlite =>
        {
            if (historyTable is not null)
                sqlite.MigrationsHistoryTable(historyTable);
        });

        return (DbContext)Activator.CreateInstance(
            contextType, BindingFlags.Instance | BindingFlags.Public | BindingFlags.NonPublic, null, [builder.Options], null)!;
    }

    /// <summary>The full design-time model, with every annotation (the runtime model drops some).</summary>
    public static IModel DesignModel(DbContext context) => context.GetService<IDesignTimeModel>().Model;

    public static string TempDatabasePath() => Path.Combine(Path.GetTempPath(), $"crossdock-rules-{Guid.NewGuid():N}.db");

    public static void DeleteDatabase(string path)
    {
        SqliteConnection.ClearAllPools();
        try
        {
            File.Delete(path);
        }
        catch (IOException)
        {
            // Best effort: the file is in the temp folder.
        }
    }

    private static List<Type> Discover()
    {
        var modulesDir = Path.Combine(RepoRoot.Find(), "src", "Modules");
        return Directory.GetFiles(modulesDir, "*.csproj", SearchOption.AllDirectories)
            .Select(p => Assembly.Load(new AssemblyName(Path.GetFileNameWithoutExtension(p))))
            .SelectMany(a => a.GetTypes())
            .Where(t => typeof(DbContext).IsAssignableFrom(t) && !t.IsAbstract)
            .OrderBy(t => t.FullName, StringComparer.Ordinal)
            .ToList();
    }
}

internal static class RepoRoot
{
    public static string Find()
    {
        var dir = new DirectoryInfo(AppContext.BaseDirectory);
        while (dir is not null && !File.Exists(Path.Combine(dir.FullName, "Crossdock.slnx")))
            dir = dir.Parent;
        return dir?.FullName ?? throw new InvalidOperationException("Crossdock.slnx not found.");
    }
}
