using Microsoft.Extensions.Hosting;

namespace Crossdock.Messaging.Exchanges;

/// <summary>
/// Opens every queue and exchange log when the app starts and recovers deliveries a crash interrupted, before the app serves
/// requests. Runs after the migration. (Every exchange command, publish and queue read also waits for it.)
/// </summary>
internal sealed class ExchangeStartupService(ExchangeBroker broker) : IHostedService
{
    public Task StartAsync(CancellationToken cancellationToken) => broker.EnsureInitializedAsync(cancellationToken);

    public Task StopAsync(CancellationToken cancellationToken) => Task.CompletedTask;
}
