using System.Collections.Concurrent;
using System.Data.Common;
using Microsoft.EntityFrameworkCore;
using Microsoft.EntityFrameworkCore.Diagnostics;

namespace Crossdock.Messaging.Competitors.Harness;

/// <summary>
/// Records when an EF Core producer commit returns, for the order id the writing flow set in <see cref="Current"/>.
/// A save without a transaction of its own (EF Core skips it for a single command) is recorded when it returns.
/// </summary>
internal sealed class CommitClock(Recorder recorder) : SaveChangesInterceptor, IDbTransactionInterceptor
{
    public static readonly AsyncLocal<Guid> Current = new();

    public Task TransactionCommittedAsync(DbTransaction transaction, TransactionEndEventData eventData, CancellationToken cancellationToken = default)
    {
        if (Current.Value != Guid.Empty)
            recorder.Committed(Current.Value);
        return Task.CompletedTask;
    }

    public void TransactionCommitted(DbTransaction transaction, TransactionEndEventData eventData)
    {
        if (Current.Value != Guid.Empty)
            recorder.Committed(Current.Value);
    }

    public override ValueTask<int> SavedChangesAsync(SaveChangesCompletedEventData eventData, int result, CancellationToken cancellationToken = default)
    {
        if (Current.Value != Guid.Empty && eventData.Context?.Database.CurrentTransaction is null)
            recorder.Committed(Current.Value);
        return ValueTask.FromResult(result);
    }
}

/// <summary>Reads back journal_mode and synchronous on the first connections an EF Core context opens, per database file.</summary>
internal sealed class PragmaReader(string product) : DbConnectionInterceptor
{
    public static ConcurrentDictionary<string, string> Seen { get; } = new();

    public override async Task ConnectionOpenedAsync(DbConnection connection, ConnectionEndEventData eventData, CancellationToken cancellationToken = default)
    {
        var key = $"{product} {Path.GetFileName(connection.DataSource)}";
        if (Seen.ContainsKey(key))
            return;
        Seen.TryAdd(key, $"journal_mode={await ScalarAsync(connection, "PRAGMA journal_mode;")} synchronous={await ScalarAsync(connection, "PRAGMA synchronous;")}");
    }

    public override void ConnectionOpened(DbConnection connection, ConnectionEndEventData eventData)
    {
        var key = $"{product} {Path.GetFileName(connection.DataSource)}";
        if (Seen.ContainsKey(key))
            return;
        Seen.TryAdd(key, $"journal_mode={ScalarAsync(connection, "PRAGMA journal_mode;").GetAwaiter().GetResult()} synchronous={ScalarAsync(connection, "PRAGMA synchronous;").GetAwaiter().GetResult()}");
    }

    private static async Task<string> ScalarAsync(DbConnection connection, string sql)
    {
        await using var command = connection.CreateCommand();
        command.CommandText = sql;
        return Convert.ToString(await command.ExecuteScalarAsync(), System.Globalization.CultureInfo.InvariantCulture) ?? "";
    }
}

internal static class DbContextOptionsExtensions
{
    public static DbContextOptionsBuilder Clocked(this DbContextOptionsBuilder options, Recorder recorder, string product) =>
        options.AddInterceptors(new CommitClock(recorder), new PragmaReader(product));
}
