using Crossdock.Messaging.Competitors.Harness;
using MassTransit;
using Microsoft.Data.Sqlite;
using Microsoft.EntityFrameworkCore;
using Microsoft.Extensions.DependencyInjection;
using Microsoft.Extensions.Hosting;
using Microsoft.Extensions.Logging;

namespace Crossdock.Messaging.Competitors.Products;

public sealed record MtOrderPlaced(Guid OrderId, string Sku, int Quantity);

public sealed class BenchOrderRow
{
    public Guid Id { get; set; }

    public string Sku { get; set; } = "";

    public int Quantity { get; set; }
}

public sealed class MtProducerDb(DbContextOptions<MtProducerDb> options) : DbContext(options)
{
    public DbSet<BenchOrderRow> Orders => Set<BenchOrderRow>();

    protected override void OnModelCreating(ModelBuilder modelBuilder)
    {
        modelBuilder.Entity<BenchOrderRow>(b =>
        {
            b.ToTable("orders");
            b.HasKey(e => e.Id);
            b.Property(e => e.Id).ValueGeneratedNever();
        });
        modelBuilder.AddInboxStateEntity();
        modelBuilder.AddOutboxMessageEntity();
        modelBuilder.AddOutboxStateEntity();
    }
}

public sealed class MtConsumerDb(DbContextOptions<MtConsumerDb> options) : DbContext(options)
{
    protected override void OnModelCreating(ModelBuilder modelBuilder)
    {
        modelBuilder.AddInboxStateEntity();
        modelBuilder.AddOutboxMessageEntity();
        modelBuilder.AddOutboxStateEntity();
    }
}

/// <summary>The consumer: no business effect. The consumer outbox (inbox) on its endpoint commits InboxState around it.</summary>
internal sealed class MtConsumer(Recorder recorder) : IConsumer<MtOrderPlaced>
{
    public Task Consume(ConsumeContext<MtOrderPlaced> context)
    {
        recorder.Body(context.Message.OrderId);
        return Task.CompletedTask;
    }
}

/// <summary>PostReceive runs after the receive pipeline, including the consumer outbox's commit (or its duplicate skip).</summary>
internal sealed class MtReceiveObserver(Recorder recorder, MassTransitProduct product) : IReceiveObserver
{
    public Task PreReceive(ReceiveContext context) => Task.CompletedTask;

    public Task PostReceive(ReceiveContext context)
    {
        var messageId = context.GetMessageId();
        if (messageId is { } id && product.OrderOf(id) is { } orderId)
        {
            if (product.IsRedelivery(id))
                recorder.Skipped();
            else
                recorder.Done(orderId);
        }

        return Task.CompletedTask;
    }

    public Task PostConsume<T>(ConsumeContext<T> context, TimeSpan duration, string consumerType)
        where T : class => Task.CompletedTask;

    public Task ConsumeFault<T>(ConsumeContext<T> context, TimeSpan duration, string consumerType, Exception exception)
        where T : class => Task.CompletedTask;

    public Task ReceiveFault(ReceiveContext context, Exception exception) => Task.CompletedTask;
}

/// <summary>
/// MassTransit 8.5.12: the EF Core transactional (bus) outbox on the producer's DbContext, delivered by the bus outbox
/// delivery service (woken by IBusOutboxNotification after each save; QueryDelay 10 ms when idle); the consumer outbox
/// (inbox) on the receive endpoint, with its own DbContext; the in-memory transport.
/// </summary>
internal sealed class MassTransitProduct(string directory, Recorder recorder) : IProduct
{
    private readonly System.Collections.Concurrent.ConcurrentDictionary<Guid, Guid> _orderOfMessage = new();
    private readonly System.Collections.Concurrent.ConcurrentDictionary<Guid, Guid> _messageOfOrder = new();
    private volatile bool _redelivering;
    private IHost? _host;

    public string Name => "MassTransit 8.5.12";

    public IReadOnlyList<string> DatabaseFiles { get; } = [Path.Combine(directory, "producer.db"), Path.Combine(directory, "consumer.db")];

    public string SkipScope => "publish the same MessageId again on the bus (in-memory transport) → consumer outbox finds InboxState → skip (IReceiveObserver.PostReceive)";

    public Guid? OrderOf(Guid messageId) => _orderOfMessage.TryGetValue(messageId, out var order) ? order : null;

    public bool IsRedelivery(Guid messageId) => _redelivering;

    public async Task StartAsync()
    {
        foreach (var file in DatabaseFiles)
            SqliteFiles.Prepare(file, Journal.Wal);
        var builder = Host.CreateApplicationBuilder(new HostApplicationBuilderSettings { ContentRootPath = directory });
        builder.Logging.ClearProviders();
        builder.Services.AddSingleton(recorder);
        builder.Services.AddDbContext<MtProducerDb>(o => o.UseSqlite(SqliteFiles.ConnectionString(DatabaseFiles[0])).Clocked(recorder, Name));
        builder.Services.AddDbContext<MtConsumerDb>(o => o.UseSqlite(SqliteFiles.ConnectionString(DatabaseFiles[1])).AddInterceptors(new PragmaReader(Name)));
        builder.Services.AddMassTransit(x =>
        {
            x.AddEntityFrameworkOutbox<MtProducerDb>(o =>
            {
                o.UseSqlite();
                o.UseBusOutbox();
                o.QueryDelay = TimeSpan.FromMilliseconds(10);
            });
            x.AddEntityFrameworkOutbox<MtConsumerDb>(o =>
            {
                o.UseSqlite();
                o.QueryDelay = TimeSpan.FromMilliseconds(10);
            });
            x.AddConsumer<MtConsumer>();
            x.AddConfigureEndpointsCallback((context, _, cfg) => cfg.UseEntityFrameworkOutbox<MtConsumerDb>(context));
            x.UsingInMemory((context, cfg) =>
            {
                cfg.ConnectReceiveObserver(new MtReceiveObserver(recorder, this));
                cfg.ConfigureEndpoints(context);
            });
        });
        _host = builder.Build();
        await using (var scope = _host.Services.CreateAsyncScope())
        {
            await scope.ServiceProvider.GetRequiredService<MtProducerDb>().Database.EnsureCreatedAsync();
            await scope.ServiceProvider.GetRequiredService<MtConsumerDb>().Database.EnsureCreatedAsync();
        }

        await _host.StartAsync();
    }

    public async Task WriteAsync(Guid orderId)
    {
        var messageId = Guid.CreateVersion7();
        _orderOfMessage[messageId] = orderId;
        _messageOfOrder[orderId] = messageId;
        await using (var scope = _host!.Services.CreateAsyncScope())
        {
            var db = scope.ServiceProvider.GetRequiredService<MtProducerDb>();
            db.Orders.Add(new BenchOrderRow { Id = orderId, Sku = "SKU-1", Quantity = 1 });
            await scope.ServiceProvider.GetRequiredService<IPublishEndpoint>().Publish(new MtOrderPlaced(orderId, "SKU-1", 1), c => c.MessageId = messageId);
            CommitClock.Current.Value = orderId;
            await db.SaveChangesAsync();
            CommitClock.Current.Value = Guid.Empty;
        }

        recorder.Committed(orderId);
    }

    public async Task PlainWriteAsync(Guid orderId)
    {
        await using var scope = _host!.Services.CreateAsyncScope();
        var db = scope.ServiceProvider.GetRequiredService<MtProducerDb>();
        db.Orders.Add(new BenchOrderRow { Id = orderId, Sku = "SKU-1", Quantity = 1 });
        await db.SaveChangesAsync();
    }

    public async Task RedeliverAsync(Guid orderId)
    {
        _redelivering = true;
        var messageId = _messageOfOrder[orderId];
        await _host!.Services.GetRequiredService<IBus>().Publish(new MtOrderPlaced(orderId, "SKU-1", 1), c => c.MessageId = messageId);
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
