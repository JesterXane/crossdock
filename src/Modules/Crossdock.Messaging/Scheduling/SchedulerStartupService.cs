using Microsoft.Extensions.Hosting;

namespace Crossdock.Messaging.Scheduling;

/// <summary>
/// Starts the scheduler when the app starts (MSG 7): rebuilds the delay index from the delay log, settles releases a crash
/// interrupted and writes audit rows a crash lost, then arms the release timer. Runs after the exchange startup.
/// </summary>
internal sealed class SchedulerStartupService(MessageScheduler scheduler) : IHostedService
{
    public Task StartAsync(CancellationToken cancellationToken) => scheduler.EnsureStartedAsync(cancellationToken);

    public Task StopAsync(CancellationToken cancellationToken) => Task.CompletedTask;
}
