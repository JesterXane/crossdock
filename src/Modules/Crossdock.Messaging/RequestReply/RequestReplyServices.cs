using Microsoft.Extensions.Hosting;
using Microsoft.Extensions.Logging;

namespace Crossdock.Messaging.RequestReply;

/// <summary>
/// At startup: rebuilds the cancel set from the cancel log and loads the reply inboxes (MSG 8), before consumer groups start.
/// At shutdown (after the consumer groups stopped, as hosted services stop in reverse order): writes the queued audit rows,
/// retrying until the host's shutdown timeout runs out (<see cref="RequestReplyAudit.StopAsync"/>).
/// </summary>
internal sealed class RequestReplyStartupService(RequestReplyBroker broker, RequestReplyAudit audit) : IHostedService
{
    public Task StartAsync(CancellationToken cancellationToken) => broker.EnsureStartedAsync(cancellationToken);

    public Task StopAsync(CancellationToken cancellationToken) => audit.StopAsync(cancellationToken);
}

/// <summary>Runs the request/reply maintenance (inbox heartbeats and expiry) once a second, by the app's clock.</summary>
internal sealed partial class RequestReplyMaintenanceService(RequestReplyBroker broker, TimeProvider time, ILogger<RequestReplyMaintenanceService> logger) : BackgroundService
{
    public static readonly TimeSpan Interval = TimeSpan.FromSeconds(1);

    protected override async Task ExecuteAsync(CancellationToken stoppingToken)
    {
        try
        {
            using var timer = new PeriodicTimer(Interval, time);
            while (await timer.WaitForNextTickAsync(stoppingToken))
            {
                try
                {
                    await broker.TickAsync(stoppingToken);
                }
                catch (Exception e) when (e is not OperationCanceledException)
                {
                    LogFailed(logger, e);
                }
            }
        }
        catch (OperationCanceledException)
        {
            // stopping
        }
    }

    [LoggerMessage(Level = LogLevel.Error, Message = "A request/reply maintenance pass failed; the next one runs on the next tick.")]
    private static partial void LogFailed(ILogger logger, Exception exception);
}
