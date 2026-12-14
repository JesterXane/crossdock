using Crossdock.Kernel;
using Crossdock.Infrastructure.ChangeLog;
using Crossdock.Messaging.Broker;
using Crossdock.Messaging.Exchanges;
using Crossdock.Messaging.Groups;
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
    /// Starts the module. With <paramref name="clock"/> it runs on that clock, and the auto-scaler's, the group
    /// coordinator's and (MSG 8) the request/reply maintenance's once-a-second timers are removed so the scenario runs them
    /// by hand, as the simulated clock moves.
    /// </summary>
    /// <remarks>
    /// <paramref name="services"/> adds the scenario's own services (MSG 9: demo modules with an outbox or event handlers).
    /// </remarks>
    public static async Task<DemoBroker> StartAsync(
        string directory, TimeProvider? clock = null, Crossdock.Resilience.IJitterSource? jitter = null, Action<IServiceCollection>? services = null)
    {
        var builder = Host.CreateApplicationBuilder(new HostApplicationBuilderSettings { ContentRootPath = directory });
        builder.Logging.ClearProviders();
        if (clock is not null)
            builder.Services.AddSingleton(clock);
        if (jitter is not null)
            builder.Services.AddSingleton(jitter);
        builder.Configuration.AddInMemoryCollection(new Dictionary<string, string?>
        {
            [$"ConnectionStrings:{MessagingModule.ConnectionStringName}"] = "Data Source=demo.db;Pooling=False",
        });
        builder.Services.AddMessagingModule(builder.Configuration);
        services?.Invoke(builder.Services);
        if (clock is not null)
        {
            foreach (var descriptor in builder.Services.Where(d => d.ServiceType == typeof(IHostedService) && (d.ImplementationType == typeof(Autoscaling.AutoscalerService) || d.ImplementationType == typeof(GroupCoordinatorService)
                         || d.ImplementationType == typeof(RequestReply.RequestReplyMaintenanceService))).ToList())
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

    public GroupCoordinator Coordinator => _host.Services.GetRequiredService<GroupCoordinator>();

    /// <summary>Runs a consumer group command that must succeed, as the demo operator.</summary>
    public async Task<T> GroupOkAsync<T>(Func<GroupCommands, Task<Result<T, GroupError>>> command)
        where T : notnull
    {
        await using var scope = _host.Services.CreateAsyncScope();
        scope.ServiceProvider.GetRequiredService<ActorContext>().Set("demo:operator");
        var result = await command(scope.ServiceProvider.GetRequiredService<GroupCommands>());
        return result.IsSuccess ? result.Value : throw new InvalidOperationException(result.Error.Message);
    }

    /// <summary>Runs a dead-letter command as <paramref name="actor"/>.</summary>
    public async Task<Result<T, Groups.DeadLetters.DeadLetterError>> DeadLettersAsync<T>(
        Func<Groups.DeadLetters.DeadLetterCommands, Task<Result<T, Groups.DeadLetters.DeadLetterError>>> command, string actor = "demo:operator")
        where T : notnull
    {
        await using var scope = _host.Services.CreateAsyncScope();
        scope.ServiceProvider.GetRequiredService<ActorContext>().Set(actor);
        return await command(scope.ServiceProvider.GetRequiredService<Groups.DeadLetters.DeadLetterCommands>());
    }

    /// <summary>Runs a dead-letter command that must succeed.</summary>
    public async Task<T> DeadLettersOkAsync<T>(
        Func<Groups.DeadLetters.DeadLetterCommands, Task<Result<T, Groups.DeadLetters.DeadLetterError>>> command, string actor = "demo:operator")
        where T : notnull
    {
        var result = await DeadLettersAsync(command, actor);
        return result.IsSuccess ? result.Value : throw new InvalidOperationException(result.Error.Message);
    }

    /// <summary>Runs a command of a scoped service (replay, shadows) as <paramref name="actor"/>; throws when it fails.</summary>
    public async Task<T> OkAsync<TService, T, TError>(Func<TService, Task<Result<T, TError>>> command, string actor = "demo:operator")
        where TService : notnull
        where T : notnull
        where TError : notnull
    {
        var result = await TryAsync(command, actor);
        return result.IsSuccess ? result.Value : throw new InvalidOperationException(result.Error.ToString());
    }

    /// <summary>Runs a command of a scoped service (replay, shadows) as <paramref name="actor"/>.</summary>
    public async Task<Result<T, TError>> TryAsync<TService, T, TError>(Func<TService, Task<Result<T, TError>>> command, string actor = "demo:operator")
        where TService : notnull
        where T : notnull
        where TError : notnull
    {
        await using var scope = _host.Services.CreateAsyncScope();
        scope.ServiceProvider.GetRequiredService<ActorContext>().Set(actor);
        return await command(scope.ServiceProvider.GetRequiredService<TService>());
    }

    /// <summary>Reads rows of the Messaging database (the audit tables) in a scope of their own.</summary>
    public async Task<T> QueryAsync<T>(Func<Data.MessagingDbContext, Task<T>> query)
    {
        await using var scope = _host.Services.CreateAsyncScope();
        return await query(scope.ServiceProvider.GetRequiredService<Data.MessagingDbContext>());
    }

    /// <summary>Creates a consumer group that reads the given topics.</summary>
    public async Task CreateGroupAsync(string name, params string[] topics)
    {
        await GroupOkAsync(c => c.HandleAsync(new CreateGroup(name)));
        foreach (var topic in topics)
            await GroupOkAsync(c => c.HandleAsync(new Subscribe(name, new SubscriptionTarget.Topic(topic))));
    }

    /// <summary>Joins a consumer group as a new member; throws when it fails.</summary>
    public async Task<GroupMember> JoinAsync(string group)
    {
        var joined = await Coordinator.JoinAsync(group);
        return joined.IsSuccess ? joined.Value : throw new InvalidOperationException(joined.Error.Message);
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
