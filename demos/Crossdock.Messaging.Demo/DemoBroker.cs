using Crossdock.Contracts;
using Crossdock.Infrastructure.ChangeLog;
using Crossdock.Messaging.Broker;
using Crossdock.Messaging.Exchanges;
using Crossdock.Messaging.Storage;
using Crossdock.Messaging.Topics;
using Microsoft.Data.Sqlite;
using Microsoft.Extensions.Configuration;
using Microsoft.Extensions.DependencyInjection;
using Microsoft.Extensions.Hosting;
using Microsoft.Extensions.Logging;

namespace Crossdock.Messaging.Demo;

/// <summary>
/// The Messaging module wired as the app wires it (topic metadata in SQLite, partition logs on disk), in the scenario's
/// temporary directory. The demo drives commands, producers and readers through it.
/// </summary>
internal sealed class DemoBroker : IAsyncDisposable
{
    private readonly IHost _host;

    private DemoBroker(IHost host) => _host = host;

    public MessageBroker Broker => _host.Services.GetRequiredService<MessageBroker>();

    public string DataDirectory => Broker.DataDirectory;

    public T Get<T>() where T : notnull => _host.Services.GetRequiredService<T>();

    /// <summary>
    /// Starts the module. With <paramref name="clock"/> it runs on that clock, and the auto-scaler's once-a-second timer is
    /// removed so the scenario evaluates it by hand, one simulated second at a time.
    /// </summary>
    public static async Task<DemoBroker> StartAsync(string directory, TimeProvider? clock = null)
    {
        var builder = Host.CreateApplicationBuilder(new HostApplicationBuilderSettings { ContentRootPath = directory });
        builder.Logging.ClearProviders();
        if (clock is not null)
            builder.Services.AddSingleton(clock);
        builder.Configuration.AddInMemoryCollection(new Dictionary<string, string?>
        {
            [$"ConnectionStrings:{MessagingModule.ConnectionStringName}"] = "Data Source=demo.db;Pooling=False",
        });
        builder.Services.AddMessagingModule(builder.Configuration);
        if (clock is not null)
        {
            foreach (var descriptor in builder.Services.Where(d => d.ServiceType == typeof(IHostedService) && d.ImplementationType == typeof(Autoscaling.AutoscalerService)).ToList())
                builder.Services.Remove(descriptor);
        }

        var host = builder.Build();
        await host.StartAsync();
        return new DemoBroker(host);
    }

    public async Task<Result<T, TopicError>> CommandAsync<T>(Func<TopicCommands, Task<Result<T, TopicError>>> command)
        where T : notnull
    {
        await using var scope = _host.Services.CreateAsyncScope();
        scope.ServiceProvider.GetRequiredService<ActorContext>().Set("demo:operator");
        return await command(scope.ServiceProvider.GetRequiredService<TopicCommands>());
    }

    public ExchangeBroker Exchanges => _host.Services.GetRequiredService<ExchangeBroker>();

    /// <summary>Runs an exchange, queue or binding command as the demo operator.</summary>
    public async Task<Result<T, ExchangeError>> ExchangeAsync<T>(Func<ExchangeCommands, Task<Result<T, ExchangeError>>> command)
        where T : notnull
    {
        await using var scope = _host.Services.CreateAsyncScope();
        scope.ServiceProvider.GetRequiredService<ActorContext>().Set("demo:operator");
        return await command(scope.ServiceProvider.GetRequiredService<ExchangeCommands>());
    }

    /// <summary>Runs an exchange command that must succeed.</summary>
    public async Task<T> ExchangeOkAsync<T>(Func<ExchangeCommands, Task<Result<T, ExchangeError>>> command)
        where T : notnull
    {
        var result = await ExchangeAsync(command);
        return result.IsSuccess ? result.Value : throw new InvalidOperationException(result.Error.Message);
    }

    public async Task<TopicLog> CreateTopicAsync(string name, int partitions, int segmentBytes = 256 * 1024, AutoscaleSettings? autoscale = null)
    {
        var created = await CommandAsync(c => c.HandleAsync(new CreateTopic(name, new LogConfig { SegmentBytes = segmentBytes }, partitions, Autoscale: autoscale)));
        if (created.IsFailure)
            throw new InvalidOperationException(created.Error.Message);
        return (await Broker.GetTopicAsync(name))!;
    }

    public async ValueTask DisposeAsync()
    {
        await _host.StopAsync();
        _host.Dispose();
        SqliteConnection.ClearAllPools();
    }
}
