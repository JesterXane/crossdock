using System.Collections.Concurrent;
using Crossdock.Wire.Events;
using Crossdock.Wire.Requests;
using Crossdock.Wire;
using Crossdock.Eventing;
using Crossdock.Eventing.Outbox;
using Crossdock.Infrastructure.ChangeLog;
using Crossdock.Messaging.Competitors.Harness;
using Microsoft.Data.Sqlite;
using Microsoft.EntityFrameworkCore;
using Microsoft.Extensions.Configuration;
using Microsoft.Extensions.DependencyInjection;
using Microsoft.Extensions.Hosting;
using Microsoft.Extensions.Logging;

namespace Crossdock.Messaging.Competitors.Products;

public sealed record OursOrderPlaced([property: WireField(1)] Guid AggregateId, [property: WireField(2)] string Sku, [property: WireField(3)] int Quantity) : IEvent
{
    public static string WireName => "bench.order-placed";

    public static ushort WireVersion => 1;

    public static string AggregateType => "bench-order";
}

internal sealed class OursOrder
{
    public Guid Id { get; set; }

    public string Sku { get; set; } = "";

    public int Quantity { get; set; }
}

internal sealed class OursProducerDb(DbContextOptions<OursProducerDb> options) : ChangeLoggedDbContext(options)
{
    public const string Prefix = "bprod_";

    public override string TablePrefix => Prefix;

    public DbSet<OursOrder> Orders => Set<OursOrder>();

    protected override void OnModelCreating(ModelBuilder modelBuilder)
    {
        base.OnModelCreating(modelBuilder);
        modelBuilder.Entity<OursOrder>(b =>
        {
            b.ToTable(Prefix + "orders");
            b.HasKey(e => e.Id);
            b.Property(e => e.Id).ValueGeneratedNever();
        });
        modelBuilder.ApplyOutbox(Prefix);
        modelBuilder.OutboxEvent<OursOrderPlaced>();
    }
}

internal sealed class OursConsumerDb(DbContextOptions<OursConsumerDb> options) : ChangeLoggedDbContext(options)
{
    public const string Prefix = "bcons_";

    public override string TablePrefix => Prefix;

    protected override void OnModelCreating(ModelBuilder modelBuilder)
    {
        base.OnModelCreating(modelBuilder);
        modelBuilder.ApplyInbox(Prefix);
    }
}

/// <summary>The handler: no business effect; the runner commits its inbox row in the handler's transaction.</summary>
internal sealed class OursHandler(Recorder recorder) : IEventHandler<OursOrderPlaced>
{
    public static string HandlerName => "record-order";

    public Task HandleAsync(OursOrderPlaced @event, EventContext context, CancellationToken cancellationToken)
    {
        recorder.Body(@event.AggregateId);
        return Task.CompletedTask;
    }
}

/// <summary>Handled fires after the inbox commit and the ack; DuplicateSkipped after a duplicate's commit and ack.</summary>
internal sealed class OursProbe(Recorder recorder) : IEventingProbe
{
    public ConcurrentDictionary<Guid, OutgoingEvent> Published { get; } = new();

    void IEventingProbe.Published(string module, OutgoingEvent @event, EventPublished result) => Published[@event.AggregateId] = @event;

    void IEventingProbe.Handled(string handler, EventDelivery delivery) => recorder.Done(delivery.AggregateId);

    void IEventingProbe.DuplicateSkipped(string handler, EventDelivery delivery) => recorder.Skipped();
}

internal sealed class DatabaseCreator<TContext>(IServiceProvider services) : IHostedService
    where TContext : DbContext
{
    public async Task StartAsync(CancellationToken cancellationToken)
    {
        await using var scope = services.CreateAsyncScope();
        await scope.ServiceProvider.GetRequiredService<TContext>().Database.EnsureCreatedAsync(cancellationToken);
    }

    public Task StopAsync(CancellationToken cancellationToken) => Task.CompletedTask;
}

/// <summary>
/// Crossdock: the Messaging module (broker) as the app adds it, a producing module with an outbox and a consuming module
/// with one inbox handler, each on its own SQLite file, all in one host. Options are the defaults.
/// </summary>
internal sealed class Ours(string directory, Journal journal, Recorder recorder) : IProduct
{
    public const string ProducerModule = "producer";
    public const string ConsumerModule = "consumer";

    private readonly OursProbe _probe = new(recorder);
    private IHost? _host;

    public string Name => journal == Journal.Wal ? "Crossdock (WAL)" : "Crossdock (DELETE, app setting)";

    public IReadOnlyList<string> DatabaseFiles { get; } =
        [Path.Combine(directory, "messaging.db"), Path.Combine(directory, "producer.db"), Path.Combine(directory, "consumer.db")];

    public string SkipScope => "publish the same event again to the broker → queue → runner finds the inbox row → commit + ack (IEventingProbe.DuplicateSkipped)";

    public async Task StartAsync()
    {
        foreach (var file in DatabaseFiles)
            SqliteFiles.Prepare(file, journal);
        var builder = Host.CreateApplicationBuilder(new HostApplicationBuilderSettings { ContentRootPath = directory });
        builder.Logging.ClearProviders();
        builder.Configuration.AddInMemoryCollection(new Dictionary<string, string?>
        {
            [$"ConnectionStrings:{MessagingModule.ConnectionStringName}"] = "Data Source=messaging.db",
        });
        builder.Services.AddMessagingModule(builder.Configuration);
        builder.Services.AddSingleton<IEventingProbe>(_probe);
        builder.Services.AddSingleton(recorder);
        AddContext<OursProducerDb>(builder.Services, DatabaseFiles[1], clock: true);
        builder.Services.AddOutbox<OursProducerDb>(ProducerModule);
        AddContext<OursConsumerDb>(builder.Services, DatabaseFiles[2], clock: false);
        builder.Services.AddEventHandler<OursConsumerDb, OursOrderPlaced, OursHandler>(ConsumerModule, ProducerModule);
        _host = builder.Build();
        await _host.StartAsync();
    }

    private void AddContext<TContext>(IServiceCollection services, string path, bool clock)
        where TContext : DbContext
    {
        services.AddDbContext<TContext>((sp, o) =>
        {
            o.UseSqlite(SqliteFiles.ConnectionString(path)).AddInterceptors(sp.GetRequiredService<ChangeLogInterceptor>());
            if (clock)
                o.Clocked(recorder, Name);
            else
                o.AddInterceptors(new PragmaReader(Name));
        });
        services.AddHostedService<DatabaseCreator<TContext>>();
    }

    public async Task WriteAsync(Guid orderId)
    {
        await using var scope = _host!.Services.CreateAsyncScope();
        scope.ServiceProvider.GetRequiredService<ActorContext>().Set("bench");
        var db = scope.ServiceProvider.GetRequiredService<OursProducerDb>();
        db.Orders.Add(new OursOrder { Id = orderId, Sku = "SKU-1", Quantity = 1 });
        await scope.ServiceProvider.GetRequiredService<OutboxWriter<OursProducerDb>>().AddAsync(new OursOrderPlaced(orderId, "SKU-1", 1));
        CommitClock.Current.Value = orderId;
        await db.SaveChangesAsync();
        CommitClock.Current.Value = Guid.Empty;
        recorder.Committed(orderId);
    }

    public async Task PlainWriteAsync(Guid orderId)
    {
        await using var scope = _host!.Services.CreateAsyncScope();
        scope.ServiceProvider.GetRequiredService<ActorContext>().Set("bench");
        var db = scope.ServiceProvider.GetRequiredService<OursProducerDb>();
        db.Orders.Add(new OursOrder { Id = orderId, Sku = "SKU-1", Quantity = 1 });
        await db.SaveChangesAsync();
    }

    public async Task RedeliverAsync(Guid orderId)
    {
        var published = await _host!.Services.GetRequiredService<IEventPublisher>().PublishAsync(_probe.Published[orderId]);
        if (published.IsFailure)
            throw new InvalidOperationException(published.Error.Message);
    }

    public async ValueTask DisposeAsync()
    {
        if (_host is null)
            return;
        await _host.StopAsync();
        _host.Dispose();
        SqliteConnection.ClearAllPools();
    }
}
