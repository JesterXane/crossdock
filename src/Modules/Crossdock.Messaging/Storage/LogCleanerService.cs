using Crossdock.Messaging.Broker;
using Microsoft.Extensions.Hosting;
using Microsoft.Extensions.Logging;

namespace Crossdock.Messaging.Storage;

/// <summary>
/// Runs the log cleaner as a hosted service: every <see cref="Interval"/> (by the app's <see cref="TimeProvider"/>) it
/// applies retention and compaction to every open partition log, then retires sealed partitions whose data retention has
/// deleted entirely (their directories are removed; their metadata rows and lineage stay).
/// </summary>
internal sealed partial class LogCleanerService(LogCleaner cleaner, MessageBroker broker, TimeProvider time, ILogger<LogCleanerService> logger) : BackgroundService
{
    /// <summary>How often the cleaner runs: 5 minutes, Kafka's log.retention.check.interval.ms.</summary>
    public static readonly TimeSpan Interval = TimeSpan.FromMinutes(5);

    protected override async Task ExecuteAsync(CancellationToken stoppingToken)
    {
        using var timer = new PeriodicTimer(Interval, time);
        try
        {
            while (await timer.WaitForNextTickAsync(stoppingToken))
                RunOnce();
        }
        catch (OperationCanceledException)
        {
            // stopping
        }
    }

    /// <summary>One pass: clean every open partition, then retire drained sealed partitions.</summary>
    public void RunOnce()
    {
        try
        {
            cleaner.RunOnce();
            foreach (var (log, error) in cleaner.Errors)
                LogCleanFailed(logger, log.Directory, error);
            broker.RetireDrainedPartitions();
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException or ObjectDisposedException)
        {
            LogPassFailed(logger, e);
        }
    }

    [LoggerMessage(Level = LogLevel.Warning, Message = "Cleaning the log in {Directory} failed; it is tried again on the next pass.")]
    private static partial void LogCleanFailed(ILogger logger, string directory, Exception exception);

    [LoggerMessage(Level = LogLevel.Warning, Message = "A log cleaner pass failed; the next one runs on schedule.")]
    private static partial void LogPassFailed(ILogger logger, Exception exception);
}
