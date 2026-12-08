using Microsoft.Data.Sqlite;

namespace Crossdock.Messaging.Competitors.Harness;

/// <summary>The journal mode every database file of a run starts in (set before any product opens it; WAL persists in the file).</summary>
internal enum Journal
{
    Wal,
    Delete,
}

internal static class SqliteFiles
{
    /// <summary>Creates the database file in the given journal mode. synchronous is left at the build's default (FULL), as the app does.</summary>
    public static string Prepare(string path, Journal journal)
    {
        using (var connection = new SqliteConnection(new SqliteConnectionStringBuilder { DataSource = path, Pooling = false }.ToString()))
        {
            connection.Open();
            using var command = connection.CreateCommand();
            command.CommandText = journal == Journal.Wal ? "PRAGMA journal_mode=WAL;" : "PRAGMA journal_mode=DELETE;";
            var mode = Convert.ToString(command.ExecuteScalar(), System.Globalization.CultureInfo.InvariantCulture);
            if (!string.Equals(mode, journal.ToString(), StringComparison.OrdinalIgnoreCase))
                throw new InvalidOperationException($"{path}: journal_mode is {mode}, not {journal}.");
        }

        return path;
    }

    /// <summary>The app's connection string form: pooling on (the default), nothing else set.</summary>
    public static string ConnectionString(string path) => new SqliteConnectionStringBuilder { DataSource = path }.ToString();

    /// <summary>The journal mode stored in a file (read after a run: WAL persists in the file; DELETE is the default).</summary>
    public static string JournalOf(string path)
    {
        using var connection = new SqliteConnection(new SqliteConnectionStringBuilder { DataSource = path, Pooling = false, Mode = SqliteOpenMode.ReadOnly }.ToString());
        connection.Open();
        using var command = connection.CreateCommand();
        command.CommandText = "PRAGMA journal_mode;";
        return Convert.ToString(command.ExecuteScalar(), System.Globalization.CultureInfo.InvariantCulture) ?? "";
    }
}
