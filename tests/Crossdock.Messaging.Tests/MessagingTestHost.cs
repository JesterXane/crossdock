using Crossdock.Infrastructure.ChangeLog;
using Crossdock.Messaging.Data;
using Microsoft.Data.Sqlite;
using Microsoft.EntityFrameworkCore;
using Microsoft.EntityFrameworkCore.Diagnostics;
using Microsoft.Extensions.Configuration;
using Microsoft.Extensions.DependencyInjection;
using Microsoft.Extensions.Hosting;
using Microsoft.Extensions.Logging;

namespace Crossdock.Messaging.Tests;

/// <summary>
/// The Messaging module wired as the app wires it (AddMessagingModule), against a migrated temporary SQLite file and a
/// temporary data directory. Optional extra interceptors (for example a SQL recorder) are added to every context.
/// </summary>
internal sealed class MessagingTestHost : IAsyncDisposable
{
    private readonly IHost _host;
    private readonly TempDirectory _dir;
    private readonly bool _ownsDirectory;

    /// <summary>The host that owns this host's directory (itself when it owns it).</summary>
    private readonly MessagingTestHost _owner;

    /// <summary>The hosts started on the owner's directory with <see cref="MessagingTestHostOptions.Reuse"/> (owner only).</summary>
    private readonly List<MessagingTestHost> _reusers = [];

    private MessagingTestHost(IHost host, TempDirectory dir, bool ownsDirectory, MessagingTestHost? owner)
    {
        _host = host;
        _dir = dir;
        _ownsDirectory = ownsDirectory;
        _owner = owner ?? this;
        lock (_owner._reusers)
        {
            if (owner is not null)
                _owner._reusers.Add(this);
        }
    }

    public IServiceProvider Services => _host.Services;

    public T Get<T>() where T : notnull => _host.Services.GetRequiredService<T>();

    public string DatabasePath => Path.Combine(_dir.Path, "messaging-test.db");

    public string DataDirectory => _host.Services.GetRequiredService<MessagingStorage>().DataDirectory;

    public long CleanerOffsetMapBytes => _host.Services.GetRequiredService<MessagingStorage>().CleanerOffsetMapBytes;

    public string ContentRoot => _dir.Path;

    public string ConnectionString => new SqliteConnectionStringBuilder { DataSource = DatabasePath, Pooling = false }.ToString();

    public static Task<MessagingTestHost> StartAsync(string? dataDirectory = null, params IInterceptor[] extraInterceptors) =>
        StartAsync(new MessagingTestHostOptions { DataDirectory = dataDirectory, ExtraInterceptors = extraInterceptors });

    /// <summary>
    /// Starts a host. With <see cref="MessagingTestHostOptions.Reuse"/> it starts on another host's directory (database and
    /// logs), as a restart would; that host must be disposed first, and the directory belongs to the first host.
    /// </summary>
    public static async Task<MessagingTestHost> StartAsync(MessagingTestHostOptions options)
    {
        var dir = options.Reuse?._dir ?? (options.ContentRoot is { } root ? new TempDirectory(root) : new TempDirectory());
        var dataDirectory = options.DataDirectory;
        var extraInterceptors = options.ExtraInterceptors;
        var builder = Host.CreateApplicationBuilder(new HostApplicationBuilderSettings { ContentRootPath = dir.Path });
        builder.Logging.ClearProviders();
        if (options.Logger is not null)
            builder.Logging.AddProvider(options.Logger);
        var settings = new Dictionary<string, string?>
        {
            [$"ConnectionStrings:{MessagingModule.ConnectionStringName}"] = "Data Source=messaging-test.db;Pooling=False",
        };
        if (dataDirectory is not null)
            settings[MessagingModule.DataDirectoryKey] = dataDirectory;
        foreach (var (key, value) in options.Settings)
            settings[key] = value;
        builder.Configuration.AddInMemoryCollection(settings);
        if (options.Time is not null)
            builder.Services.AddSingleton(options.Time);
        if (options.Jitter is not null)
            builder.Services.AddSingleton(options.Jitter);
        builder.Services.AddMessagingModule(builder.Configuration);
        options.Services?.Invoke(builder.Services);
        if (!options.BackgroundServices)
        {
            // Tests that drive the cleaner, the auto-scaler and the group coordinator by hand remove their timers, so nothing runs behind their back.
            foreach (var descriptor in builder.Services.Where(d => d.ServiceType == typeof(IHostedService)
                         && (d.ImplementationType == typeof(Autoscaling.AutoscalerService) || d.ImplementationType == typeof(Crossdock.Messaging.Groups.GroupCoordinatorService)
                             || d.ImplementationType == typeof(Crossdock.Messaging.RequestReply.RequestReplyMaintenanceService)
                             || d.ImplementationFactory is not null)).ToList())
                builder.Services.Remove(descriptor);
        }

        if (extraInterceptors.Length > 0)
            builder.Services.ConfigureDbContext<MessagingDbContext>(options => options.AddInterceptors(extraInterceptors));

        var host = builder.Build();
        await host.StartAsync(); // runs the startup migration
        return new MessagingTestHost(host, dir, options.Reuse is null && options.ContentRoot is null, options.Reuse?._owner);
    }

    /// <summary>A DI scope, like one request. Pass an actor to allow saving changes.</summary>
    public AsyncServiceScope Scope(string? actor = null)
    {
        var scope = _host.Services.CreateAsyncScope();
        if (actor is not null)
            scope.ServiceProvider.GetRequiredService<ActorContext>().Set(actor);
        return scope;
    }

    private bool _stopped;

    /// <summary>Stops the host (closing every log cleanly) but keeps its files, for a restart with <see cref="MessagingTestHostOptions.Reuse"/>.</summary>
    public async Task StopAsync()
    {
        if (_stopped)
            return;
        _stopped = true;
        await _host.StopAsync();
        _host.Dispose();
        SqliteConnection.ClearAllPools();
    }

    /// <summary>
    /// Stops the host and, when it owns its directory, deletes the directory. A host started on it with
    /// <see cref="MessagingTestHostOptions.Reuse"/> must be stopped first: on Linux the delete would succeed under the
    /// running host (POSIX unlink removes an open file's name at once) and its clean close would find no directory; on
    /// Windows the delete fails on the open files and leaves the directory half deleted. Either way the test is wrong, so
    /// it is refused here on every platform.
    /// </summary>
    public async ValueTask DisposeAsync()
    {
        await StopAsync();
        if (!_ownsDirectory)
            return;
        lock (_reusers)
        {
            if (_reusers.FirstOrDefault(h => !h._stopped) is not null)
                throw new InvalidOperationException($"The directory {_dir.Path} is still used by a host started on it with Reuse: stop or dispose that host before the host that owns the directory.");
        }

        _dir.Dispose();
    }
}

internal sealed class MessagingTestHostOptions
{
    public string? DataDirectory { get; init; }

    public IInterceptor[] ExtraInterceptors { get; init; } = [];

    /// <summary>The app clock, for example a FakeTimeProvider.</summary>
    public TimeProvider? Time { get; init; }

    /// <summary>The random part of retry waits, for example a <see cref="FixedJitter"/>; the app's random source when null.</summary>
    public Crossdock.Messaging.Groups.Retries.IRetryJitter? Jitter { get; init; }

    /// <summary>False to remove the cleaner's and auto-scaler's timers (the migration still runs).</summary>
    public bool BackgroundServices { get; init; } = true;

    /// <summary>A logger provider to capture the host's log entries; none by default.</summary>
    public ILoggerProvider? Logger { get; init; }

    /// <summary>Changes to the services after the module is added (for example a replay probe of the kill tests).</summary>
    public Action<IServiceCollection>? Services { get; init; }

    /// <summary>More configuration settings (for example MSG 9's <c>&lt;module&gt;:Outbox:*</c>).</summary>
    public IReadOnlyDictionary<string, string?> Settings { get; init; } = new Dictionary<string, string?>();

    /// <summary>Start on this (disposed) host's database and data directory.</summary>
    public MessagingTestHost? Reuse { get; init; }

    /// <summary>Start on the database and data directory in this content root, which the host does not own (a child process uses it).</summary>
    public string? ContentRoot { get; init; }
}

internal static class ServiceScopeExtensions
{
    public static MessagingDbContext Db(this AsyncServiceScope scope) => scope.ServiceProvider.GetRequiredService<MessagingDbContext>();

    public static T Get<T>(this AsyncServiceScope scope) where T : notnull => scope.ServiceProvider.GetRequiredService<T>();
}
