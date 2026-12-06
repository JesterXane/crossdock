using Crossdock.Messaging.Broker;
using Crossdock.Messaging.Exchanges;
using Crossdock.Messaging.Groups;
using Microsoft.Extensions.Hosting;
using Microsoft.Extensions.Logging;

namespace Crossdock.Messaging.Storage;

/// <summary>
/// Runs the log cleaner as a hosted service: every <see cref="Interval"/> (by the app's <see cref="TimeProvider"/>) it
/// applies consumed retention to the queues that groups read, retention and compaction to every open partition log, then the
/// exchange logs' retention hold (after the queues' own retention, so expired or consumed pointers no longer hold anything), then retires sealed partitions whose data retention has
/// deleted entirely (their directories are removed; their metadata rows and lineage stay), and finally deletes the logs of
/// deleted exchanges that nothing references any more.
/// </summary>
internal sealed partial class LogCleanerService(
    LogCleaner cleaner, MessageBroker broker, ExchangeBroker exchanges, GroupCoordinator groups, TimeProvider time, ILogger<LogCleanerService> logger)
    : BackgroundService
{
    /// <summary>How often the cleaner runs: 5 minutes, Kafka's log.retention.check.interval.ms.</summary>
    public static readonly TimeSpan Interval = TimeSpan.FromMinutes(5);

    private PeriodicTimer? _timer;

    /// <summary>
    /// Starts the schedule when the host starts: the timer exists once StartAsync returns, so the first pass is exactly one
    /// interval after startup by the app's clock, however late the background loop gets its thread.
    /// </summary>
    public override Task StartAsync(CancellationToken cancellationToken)
    {
        _timer = new PeriodicTimer(Interval, time);
        return base.StartAsync(cancellationToken);
    }

    protected override async Task ExecuteAsync(CancellationToken stoppingToken)
    {
        using var timer = _timer ?? new PeriodicTimer(Interval, time);
        try
        {
            while (await timer.WaitForNextTickAsync(stoppingToken))
            {
                await ApplyConsumedRetentionAsync(stoppingToken);
                RunOnce();
                await DeleteDrainedExchangeLogsAsync(stoppingToken);
            }
        }
        catch (OperationCanceledException)
        {
            // stopping
        }
    }

    /// <summary>One pass: clean every open partition, apply the exchange logs' retention hold, then retire drained sealed partitions.</summary>
    public void RunOnce()
    {
        try
        {
            cleaner.RunOnce();
            foreach (var (log, error) in cleaner.Errors)
                LogCleanFailed(logger, log.Directory, error);
            exchanges.ApplyRetentionHolds();
            broker.RetireDrainedPartitions();
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException or ObjectDisposedException)
        {
            LogPassFailed(logger, e);
        }
    }

    /// <summary>
    /// Consumed retention (MSG 4): deletes the queue segments every group reading the queue has committed past, before the
    /// retention hold runs, so the hold releases what their pointers held.
    /// </summary>
    public async Task ApplyConsumedRetentionAsync(CancellationToken cancellationToken)
    {
        try
        {
            await groups.ApplyConsumedRetentionAsync(cancellationToken);
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException or ObjectDisposedException or InvalidOperationException)
        {
            LogPassFailed(logger, e);
        }
    }

    /// <summary>Deletes the logs of deleted exchanges that no pointer references any more.</summary>
    public async Task DeleteDrainedExchangeLogsAsync(CancellationToken cancellationToken)
    {
        try
        {
            await exchanges.DeleteDrainedExchangeLogsAsync(cancellationToken);
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException or ObjectDisposedException or InvalidOperationException)
        {
            LogPassFailed(logger, e);
        }
    }

    [LoggerMessage(Level = LogLevel.Warning, Message = "Cleaning the log in {Directory} failed; it is tried again on the next pass.")]
    private static partial void LogCleanFailed(ILogger logger, string directory, Exception exception);

    [LoggerMessage(Level = LogLevel.Warning, Message = "A log cleaner pass failed; the next one runs on schedule.")]
    private static partial void LogPassFailed(ILogger logger, Exception exception);
}
