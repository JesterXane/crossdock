using Crossdock.Infrastructure.ChangeLog;
using Crossdock.Messaging.Broker;
using Crossdock.Messaging.Exchanges;
using Crossdock.Messaging.Groups;
using Crossdock.Messaging.Groups.DeadLetters;
using Crossdock.Messaging.Storage;
using Crossdock.Messaging.Topics;
using Microsoft.Data.Sqlite;
using Microsoft.Extensions.Configuration;
using Microsoft.Extensions.DependencyInjection;
using Microsoft.Extensions.Hosting;
using Microsoft.Extensions.Logging;

namespace Crossdock.Messaging.Benchmarks;

/// <summary>
/// The Messaging module wired as the app wires it, on a temporary SQLite file and data directory, for the topic
/// benchmarks. The cleaner and auto-scaler timers run as in the app, but auto-scaling is off on every benchmark topic.
/// </summary>
internal sealed class BenchmarkBroker : IAsyncDisposable
{
    private readonly IHost _host;
    private readonly string _directory;

    private BenchmarkBroker(IHost host, string directory)
    {
        _host = host;
        _directory = directory;
    }

    public MessageBroker Broker => _host.Services.GetRequiredService<MessageBroker>();

    public ExchangeBroker Exchanges => _host.Services.GetRequiredService<ExchangeBroker>();

    public GroupCoordinator Coordinator => _host.Services.GetRequiredService<GroupCoordinator>();

    public IServiceProvider Services => _host.Services;

    /// <summary>The broker's directory (database and logs).</summary>
    public string Directory => _directory;

    /// <summary>When true, disposing keeps the directory, so another broker can start on it (a restart).</summary>
    public bool KeepFiles { get; set; }

    /// <summary>Starts a broker on a new temporary directory, or on <paramref name="directory"/> (a restart).</summary>
    public static async Task<BenchmarkBroker> StartAsync(string? directory = null)
    {
        directory ??= BenchmarkLogs.NewDirectory();
        System.IO.Directory.CreateDirectory(directory);
        var builder = Host.CreateApplicationBuilder(new HostApplicationBuilderSettings { ContentRootPath = directory });
        builder.Logging.ClearProviders();
        builder.Configuration.AddInMemoryCollection(new Dictionary<string, string?>
        {
            [$"ConnectionStrings:{MessagingModule.ConnectionStringName}"] = "Data Source=bench.db;Pooling=False",
        });
        builder.Services.AddMessagingModule(builder.Configuration);
        var host = builder.Build();
        await host.StartAsync();
        return new BenchmarkBroker(host, directory);
    }

    public async Task<T> CommandAsync<T>(Func<TopicCommands, Task<T>> command)
    {
        await using var scope = _host.Services.CreateAsyncScope();
        scope.ServiceProvider.GetRequiredService<ActorContext>().Set("benchmark");
        return await command(scope.ServiceProvider.GetRequiredService<TopicCommands>());
    }

    /// <summary>Runs an exchange command in its own scope; throws when it fails.</summary>
    public async Task<T> ExchangeAsync<T>(Func<ExchangeCommands, Task<Crossdock.Contracts.Result<T, ExchangeError>>> command)
        where T : notnull
    {
        await using var scope = _host.Services.CreateAsyncScope();
        scope.ServiceProvider.GetRequiredService<ActorContext>().Set("benchmark");
        var result = await command(scope.ServiceProvider.GetRequiredService<ExchangeCommands>());
        return result.IsSuccess ? result.Value : throw new InvalidOperationException(result.Error.Message);
    }

    /// <summary>Runs a consumer group command in its own scope; throws when it fails.</summary>
    public async Task<T> GroupAsync<T>(Func<GroupCommands, Task<Crossdock.Contracts.Result<T, GroupError>>> command)
        where T : notnull
    {
        await using var scope = _host.Services.CreateAsyncScope();
        scope.ServiceProvider.GetRequiredService<ActorContext>().Set("benchmark");
        var result = await command(scope.ServiceProvider.GetRequiredService<GroupCommands>());
        return result.IsSuccess ? result.Value : throw new InvalidOperationException(result.Error.Message);
    }

    /// <summary>Runs a dead-letter command in its own scope; throws when it fails.</summary>
    public async Task<T> DeadLettersAsync<T>(Func<DeadLetterCommands, Task<Crossdock.Contracts.Result<T, DeadLetterError>>> command)
        where T : notnull
    {
        await using var scope = _host.Services.CreateAsyncScope();
        scope.ServiceProvider.GetRequiredService<ActorContext>().Set("benchmark");
        var result = await command(scope.ServiceProvider.GetRequiredService<DeadLetterCommands>());
        return result.IsSuccess ? result.Value : throw new InvalidOperationException(result.Error.Message);
    }

    /// <summary>Runs a command of any scoped service in its own scope, with the benchmark actor.</summary>
    public async Task<T> ScopedAsync<TService, T>(Func<TService, Task<T>> command)
        where TService : notnull
    {
        await using var scope = _host.Services.CreateAsyncScope();
        scope.ServiceProvider.GetRequiredService<ActorContext>().Set("benchmark");
        return await command(scope.ServiceProvider.GetRequiredService<TService>());
    }

    /// <summary>Joins a consumer group as a new dynamic member; throws when it fails.</summary>
    public async Task<GroupMember> JoinAsync(string group)
    {
        var joined = await Coordinator.JoinAsync(group);
        return joined.IsSuccess ? joined.Value : throw new InvalidOperationException(joined.Error.Message);
    }

    public async Task<TopicLog> CreateTopicAsync(string name, int partitions, int segmentBytes = 32 * 1024 * 1024)
    {
        var created = await CommandAsync(c => c.HandleAsync(new CreateTopic(
            name, new LogConfig { SegmentBytes = segmentBytes }, partitions, new PartitionBounds(1, 4096))));
        if (created.IsFailure)
            throw new InvalidOperationException(created.Error.Message);
        return (await Broker.GetTopicAsync(name))!;
    }

    public async ValueTask DisposeAsync()
    {
        await _host.StopAsync();
        _host.Dispose();
        SqliteConnection.ClearAllPools();
        if (!KeepFiles)
            BenchmarkLogs.Delete(_directory);
    }
}
