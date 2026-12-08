using System.Diagnostics;
using Microsoft.Data.Sqlite;

namespace Crossdock.Messaging.Competitors;

/// <summary>
/// The hardware floor of the MSG 9 workload on this machine: the latency of one durable flush of the data disk (4 KiB
/// write + FileStream.Flush(true), which calls FlushFileBuffers on Windows and fsync on Linux), and the rate of the
/// smallest durable SQLite commit (one 1-row INSERT) in WAL mode at the app's synchronous level (FULL).
/// </summary>
internal static class Floor
{
    public static void Run(string directory, int iterations, int runs)
    {
        Directory.CreateDirectory(directory);
        Console.WriteLine($"directory={directory} iterations={iterations} runs={runs}");
        Report("flush 4 KiB + Flush(true)", runs, () => FlushLoop(directory, iterations));
        Report("SQLite WAL synchronous=FULL 1-row commit", runs, () => SqliteLoop(directory, iterations));
    }

    private static void Report(string name, int runs, Func<double[]> run)
    {
        run(); // warmup
        var results = new List<(double P50, double P99, double OpsPerSecond)>();
        for (var i = 0; i < runs; i++)
        {
            var samples = run();
            Array.Sort(samples);
            results.Add((Percentile(samples, 0.50), Percentile(samples, 0.99), samples.Length / (samples.Sum() / 1000.0)));
        }

        Console.WriteLine($"{name}: runs={runs}");
        Console.WriteLine($"  p50 ms   median={Median(results.Select(r => r.P50)):F3} min={results.Min(r => r.P50):F3} max={results.Max(r => r.P50):F3}");
        Console.WriteLine($"  p99 ms   median={Median(results.Select(r => r.P99)):F3} min={results.Min(r => r.P99):F3} max={results.Max(r => r.P99):F3}");
        Console.WriteLine($"  ops/s    median={Median(results.Select(r => r.OpsPerSecond)):F0} min={results.Min(r => r.OpsPerSecond):F0} max={results.Max(r => r.OpsPerSecond):F0}");
    }

    private static double[] FlushLoop(string directory, int iterations)
    {
        var path = Path.Combine(directory, "flush-" + Guid.NewGuid().ToString("N") + ".bin");
        var block = new byte[4096];
        Random.Shared.NextBytes(block);
        var samples = new double[iterations];
        using (var file = new FileStream(path, FileMode.CreateNew, FileAccess.Write, FileShare.None, 1, FileOptions.None))
        {
            for (var i = 0; i < iterations; i++)
            {
                var start = Stopwatch.GetTimestamp();
                file.Write(block);
                file.Flush(flushToDisk: true);
                samples[i] = Stopwatch.GetElapsedTime(start).TotalMilliseconds;
            }
        }

        File.Delete(path);
        return samples;
    }

    private static double[] SqliteLoop(string directory, int iterations)
    {
        var path = Path.Combine(directory, "commit-" + Guid.NewGuid().ToString("N") + ".db");
        var samples = new double[iterations];
        using (var connection = new SqliteConnection(new SqliteConnectionStringBuilder { DataSource = path, Pooling = false }.ToString()))
        {
            connection.Open();
            Exec(connection, "PRAGMA journal_mode=WAL;");
            Exec(connection, "PRAGMA synchronous=FULL;");
            Exec(connection, "CREATE TABLE t (id INTEGER PRIMARY KEY, v BLOB NOT NULL);");
            using var insert = connection.CreateCommand();
            insert.CommandText = "INSERT INTO t (v) VALUES ($v);";
            var value = insert.Parameters.Add("$v", SqliteType.Blob);
            value.Value = new byte[64];
            for (var i = 0; i < iterations; i++)
            {
                var start = Stopwatch.GetTimestamp();
                using var tx = connection.BeginTransaction();
                insert.Transaction = tx;
                insert.ExecuteNonQuery();
                tx.Commit();
                samples[i] = Stopwatch.GetElapsedTime(start).TotalMilliseconds;
            }
        }

        SqliteConnection.ClearAllPools();
        foreach (var file in Directory.GetFiles(directory, Path.GetFileName(path) + "*"))
            File.Delete(file);
        return samples;
    }

    public static string SqliteSettings(string directory)
    {
        Directory.CreateDirectory(directory);
        var path = Path.Combine(directory, "settings-" + Guid.NewGuid().ToString("N") + ".db");
        string result;
        using (var connection = new SqliteConnection(new SqliteConnectionStringBuilder { DataSource = path, Pooling = false }.ToString()))
        {
            connection.Open();
            result = $"sqlite_version={Scalar(connection, "select sqlite_version()")} default journal_mode={Scalar(connection, "pragma journal_mode")} default synchronous={Scalar(connection, "pragma synchronous")}";
        }

        SqliteConnection.ClearAllPools();
        foreach (var file in Directory.GetFiles(directory, Path.GetFileName(path) + "*"))
            File.Delete(file);
        return result;
    }

    private static void Exec(SqliteConnection connection, string sql)
    {
        using var command = connection.CreateCommand();
        command.CommandText = sql;
        command.ExecuteNonQuery();
    }

    private static string Scalar(SqliteConnection connection, string sql)
    {
        using var command = connection.CreateCommand();
        command.CommandText = sql;
        return Convert.ToString(command.ExecuteScalar(), System.Globalization.CultureInfo.InvariantCulture) ?? "";
    }

    private static double Percentile(double[] sorted, double p) => sorted[Math.Clamp((int)Math.Ceiling(p * sorted.Length) - 1, 0, sorted.Length - 1)];

    private static double Median(IEnumerable<double> values)
    {
        var sorted = values.OrderBy(v => v).ToArray();
        return sorted.Length % 2 == 1 ? sorted[sorted.Length / 2] : (sorted[sorted.Length / 2 - 1] + sorted[sorted.Length / 2]) / 2;
    }
}
