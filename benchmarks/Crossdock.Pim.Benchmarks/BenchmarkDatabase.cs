using System.Diagnostics;
using System.Globalization;
using Crossdock.Infrastructure.Keys;
using Crossdock.Pim.Data;
using Crossdock.Pim.Domain;
using Microsoft.Data.Sqlite;
using Microsoft.EntityFrameworkCore;

namespace Crossdock.Pim.Benchmarks;

/// <summary>
/// A temporary SQLite file with the PIM schema (from the real migrations) and a large number of items.
/// Items are bulk-inserted with plain ADO.NET for speed, so they bypass the change log; that is fine for a benchmark.
/// Each item has a BASE level, a CASE of 12 and GTINs.
/// </summary>
internal sealed class BenchmarkDatabase : IDisposable
{
    private static readonly DateTimeOffset IdTimestamp = new(2026, 1, 1, 0, 0, 0, TimeSpan.Zero);

    public BenchmarkDatabase(int itemCount)
    {
        ItemCount = itemCount;
        FilePath = Path.Combine(Path.GetTempPath(), $"crossdock-pim-bench-{Guid.NewGuid():N}.db");
        ConnectionString = new SqliteConnectionStringBuilder { DataSource = FilePath }.ToString();

        var stopwatch = Stopwatch.StartNew();
        using (var db = new PimDbContext(new DbContextOptionsBuilder<PimDbContext>()
                   .UseSqlite(ConnectionString, sqlite => sqlite.MigrationsHistoryTable(PimDbContext.MigrationsHistoryTable))
                   .Options))
        {
            db.Database.Migrate();
        }

        Seed();
        Console.WriteLine($"// Seeded {itemCount:N0} items into {FilePath} in {stopwatch.Elapsed.TotalSeconds:N1} s");
    }

    public int ItemCount { get; }
    public string FilePath { get; }
    public string ConnectionString { get; }

    public static Guid ItemId(int index) => UuidV7.Deterministic(IdTimestamp, (ulong)index + 1);

    public static string Sku(int index) => $"BENCH-{index:D7}";

    public void Dispose()
    {
        SqliteConnection.ClearAllPools();
        try
        {
            File.Delete(FilePath);
        }
        catch (IOException)
        {
            // Best effort: the file is in the temp folder.
        }
    }

    private void Seed()
    {
        using var connection = new SqliteConnection(ConnectionString);
        connection.Open();
        using (var pragma = connection.CreateCommand())
        {
            pragma.CommandText = "PRAGMA journal_mode = WAL; PRAGMA synchronous = OFF;";
            pragma.ExecuteNonQuery();
        }

        using var transaction = connection.BeginTransaction();
        var item = Command(connection, "INSERT INTO pim_items (Id, Sku, BaseUnitCode) VALUES ($1, $2, 'EA')", 2);
        var description = Command(connection,
            "INSERT INTO pim_item_descriptions (ItemId, LocaleCode, ChannelCode, Text) VALUES ($1, 'en-US', 'DEFAULT', $2)", 2);
        var level = Command(connection,
            "INSERT INTO pim_pack_levels (ItemId, LevelRoleCode, Length, Width, Height, LengthUnitCode, GrossWeight, NetWeight, WeightUnitCode) " +
            "VALUES ($1, $2, $3, $4, $5, 'CMT', $6, $7, 'KGM')", 7);
        var packageType = Command(connection,
            "INSERT INTO pim_pack_level_package_types (ItemId, LevelRoleCode, PackageTypeCode) VALUES ($1, 'CASE', 'XCS')", 1);
        var contents = Command(connection,
            "INSERT INTO pim_pack_level_contents (ItemId, LevelRoleCode, ContainedLevelRoleCode, Quantity) VALUES ($1, 'CASE', 'BASE', '12')", 1);
        var gtin = Command(connection, "INSERT INTO pim_pack_level_gtins (ItemId, LevelRoleCode, Gtin) VALUES ($1, $2, $3)", 3);

        for (var i = 0; i < ItemCount; i++)
        {
            // EF Core stores Guid as upper-case text on SQLite.
            var id = ItemId(i).ToString("D").ToUpperInvariant();
            Run(item, id, Sku(i));
            Run(description, id, $"Benchmark item {i}");
            Run(level, id, LevelRoles.Base, "10", "5", "2", "0.25", "0.2");
            Run(level, id, LevelRoles.Case, "31", "21", "11", "3.4", "2.4");
            Run(packageType, id);
            Run(contents, id);

            var baseGtin13 = Gtin.WithCheckDigit("952" + i.ToString("D9", CultureInfo.InvariantCulture));
            Run(gtin, id, LevelRoles.Base, "0" + baseGtin13);
            Run(gtin, id, LevelRoles.Case, Gtin.ForPackagingLevel(2, baseGtin13));
        }

        transaction.Commit();

        using var analyze = connection.CreateCommand();
        analyze.CommandText = "ANALYZE;";
        analyze.ExecuteNonQuery();
    }

    private static SqliteCommand Command(SqliteConnection connection, string sql, int parameterCount)
    {
        var command = connection.CreateCommand();
        command.CommandText = sql;
        for (var p = 1; p <= parameterCount; p++)
            command.Parameters.Add(new SqliteParameter("$" + p, SqliteType.Text));
        command.Prepare();
        return command;
    }

    private static void Run(SqliteCommand command, params string[] values)
    {
        for (var p = 0; p < values.Length; p++)
            command.Parameters[p].Value = values[p];
        command.ExecuteNonQuery();
    }
}
