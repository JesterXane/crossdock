using System.Collections.Concurrent;
using System.Diagnostics;
using Crossdock.Contracts.Messaging;
using Crossdock.Contracts.Wire;
using Crossdock.Eventing;
using Crossdock.Eventing.Inbox;
using Crossdock.Eventing.Outbox;
using Crossdock.Infrastructure.ChangeLog;
using Crossdock.Infrastructure.Normalization;
using Crossdock.Messaging.Events;
using Crossdock.Messaging.Groups.Retries;
using Microsoft.Data.Sqlite;
using Microsoft.EntityFrameworkCore;
using Microsoft.EntityFrameworkCore.Diagnostics;
using Microsoft.Extensions.DependencyInjection;
using Microsoft.Extensions.Hosting;

namespace Crossdock.Messaging.Tests.Events;

// ---- Test events (Contracts-style records) ----

public sealed record TestOrderPlaced([property: WireField(1)] Guid AggregateId, [property: WireField(2)] string Sku, [property: WireField(3)] int Quantity) : IEvent
{
    public static string WireName => "test.order-placed";

    public static ushort WireVersion => 1;

    public static string AggregateType => "test-order";
}

public sealed record TestAddress([property: WireField(1)] string Street, [property: WireField(2)] string City);

public sealed record TestLine([property: WireField(1)] string Sku, [property: WireField(2)] int Quantity, [property: WireField(3)] string? Lot);

public enum TestShipMode
{
    Ground = 0,
    Air = 1,
}

/// <summary>An event with every kind of field: nested, optional scalar and record, lists of records and of scalars.</summary>
public sealed record TestShipmentPlanned(
    [property: WireField(1)] Guid AggregateId,
    [property: WireField(2)] TestAddress ShipTo,
    [property: WireField(3)] string? Note,
    [property: WireField(4)] int? Priority,
    [property: WireField(5)] TestAddress? ReturnTo,
    [property: WireField(6)] IReadOnlyList<TestLine> Lines,
    [property: WireField(7)] IReadOnlyList<string> Tags,
    [property: WireField(8)] decimal Weight,
    [property: WireField(9)] DateTimeOffset DueAt,
    [property: WireField(10)] TestShipMode Mode) : IEvent
{
    public static string WireName => "test.shipment-planned";

    public static ushort WireVersion => 1;

    public static string AggregateType => "test-shipment";
}

// ---- The test-only producing module ----

internal sealed class TestOrder
{
    public Guid Id { get; set; }

    public string Sku { get; set; } = "";

    public int Quantity { get; set; }
}

internal sealed class TestProducerDbContext(DbContextOptions<TestProducerDbContext> options) : ChangeLoggedDbContext(options)
{
    public const string Prefix = "tprod_";

    public override string TablePrefix => Prefix;

    public DbSet<TestOrder> Orders => Set<TestOrder>();

    protected override void OnModelCreating(ModelBuilder modelBuilder)
    {
        base.OnModelCreating(modelBuilder);
        modelBuilder.Entity<TestOrder>(b =>
        {
            b.ToTable(Prefix + "orders");
            b.HasKey(e => e.Id);
            b.Property(e => e.Id).ValueGeneratedNever();
            b.HasFunctionalDependency(e => e.Id, e => new { e.Sku, e.Quantity });
        });
        modelBuilder.ApplyOutbox(Prefix);
        modelBuilder.OutboxEvent<TestOrderPlaced>();
        modelBuilder.OutboxEvent<TestShipmentPlanned>();
        modelBuilder.OutboxEvent<TestReadingTaken>();
    }
}

// ---- The test-only consuming module ----

internal sealed class TestStock
{
    public string Sku { get; set; } = "";

    public int Reserved { get; set; }
}

internal sealed class TestReceipt
{
    public Guid Id { get; set; }

    public Guid OrderId { get; set; }

    public long Sequence { get; set; }

    public string Sku { get; set; } = "";

    /// <summary>The order the handler ran in (a process-wide counter).</summary>
    public long Ordinal { get; set; }
}

internal sealed class TestConsumerDbContext(DbContextOptions<TestConsumerDbContext> options) : ChangeLoggedDbContext(options)
{
    public const string Prefix = "tcons_";

    public override string TablePrefix => Prefix;

    public DbSet<TestStock> Stock => Set<TestStock>();

    public DbSet<TestReceipt> Receipts => Set<TestReceipt>();

    protected override void OnModelCreating(ModelBuilder modelBuilder)
    {
        base.OnModelCreating(modelBuilder);
        modelBuilder.Entity<TestStock>(b =>
        {
            b.ToTable(Prefix + "stock");
            b.HasKey(e => e.Sku);
            b.HasFunctionalDependency(e => e.Sku, e => e.Reserved);
        });
        modelBuilder.Entity<TestReceipt>(b =>
        {
            b.ToTable(Prefix + "receipts");
            b.HasKey(e => e.Id);
            b.Property(e => e.Id).ValueGeneratedNever();
            b.HasIndex(e => e.OrderId);
            b.HasQueryPath("by-order", e => e.OrderId);
            b.HasFunctionalDependency(e => e.Id, e => new { e.OrderId, e.Sequence, e.Sku, e.Ordinal });
        });
        modelBuilder.ApplyInbox(Prefix);
    }
}

/// <summary>What the test handlers do: fail on demand, and count what they ran.</summary>
internal sealed class TestHandlerBehaviour
{
    private long _ordinal;

    /// <summary>When it returns an exception, the handler throws it (the transaction rolls back).</summary>
    public Func<TestOrderPlaced, EventContext, Exception?>? FailWith { get; set; }

    public ConcurrentQueue<TestShipmentPlanned> Shipments { get; } = new();

    public long NextOrdinal() => Interlocked.Increment(ref _ordinal);
}

/// <summary>Reserves stock for an order and writes a receipt: not idempotent by itself, so a second run would show.</summary>
internal sealed class ReserveStockHandler(TestConsumerDbContext db, TestHandlerBehaviour behaviour) : IEventHandler<TestOrderPlaced>
{
    public static string HandlerName => "reserve-stock";

    public async Task HandleAsync(TestOrderPlaced @event, EventContext context, CancellationToken cancellationToken)
    {
        if (behaviour.FailWith?.Invoke(@event, context) is { } failure)
            throw failure;
        var stock = await db.Stock.FindAsync([@event.Sku], cancellationToken);
        if (stock is null)
            db.Stock.Add(new TestStock { Sku = @event.Sku, Reserved = @event.Quantity });
        else
            stock.Reserved += @event.Quantity;
        db.Receipts.Add(new TestReceipt
        {
            Id = Guid.CreateVersion7(), OrderId = @event.AggregateId, Sequence = context.AggregateSequence, Sku = @event.Sku, Ordinal = behaviour.NextOrdinal(),
        });
    }
}

/// <summary>Records each shipment it is given (the mapping tests compare it with what was written).</summary>
internal sealed class RecordShipmentHandler(TestHandlerBehaviour behaviour) : IEventHandler<TestShipmentPlanned>
{
    public static string HandlerName => "record-shipment";

    public Task HandleAsync(TestShipmentPlanned @event, EventContext context, CancellationToken cancellationToken)
    {
        behaviour.Shipments.Enqueue(@event);
        return Task.CompletedTask;
    }
}

/// <summary>Records what the dispatcher and the runners do; optionally holds a publish back or fails after one.</summary>
internal sealed class RecordingProbe : IEventingProbe
{
    public ConcurrentQueue<OutgoingEvent> Publishing { get; } = new();

    public ConcurrentQueue<OutgoingEvent> Published { get; } = new();

    public ConcurrentQueue<(Guid AggregateId, EventPublishErrorCode Code, TimeSpan Backoff)> Held { get; } = new();

    public ConcurrentQueue<EventDelivery> Handled { get; } = new();

    public ConcurrentQueue<EventDelivery> Duplicates { get; } = new();

    public ConcurrentQueue<(EventDelivery Delivery, bool Retryable, string Reason)> Failures { get; } = new();

    public int PrunedRows => _pruned;

    private int _pruned;

    /// <summary>Runs before each publish; the publish waits for it.</summary>
    public Func<OutgoingEvent, CancellationToken, Task>? BeforePublish { get; set; }

    /// <summary>Runs after each publish succeeded (before the row is deleted); may throw to simulate a crash there.</summary>
    public Action<OutgoingEvent>? AfterPublish { get; set; }

    public async Task BeforePublishAsync(string module, OutgoingEvent @event, CancellationToken cancellationToken)
    {
        Publishing.Enqueue(@event);
        if (BeforePublish is { } before)
            await before(@event, cancellationToken);
    }

    void IEventingProbe.Published(string module, OutgoingEvent @event, EventPublished result)
    {
        Published.Enqueue(@event);
        AfterPublish?.Invoke(@event);
    }

    void IEventingProbe.Held(string module, Guid aggregateId, EventPublishError error, TimeSpan backoff) => Held.Enqueue((aggregateId, error.Code, backoff));

    void IEventingProbe.Handled(string handler, EventDelivery delivery) => Handled.Enqueue(delivery);

    void IEventingProbe.DuplicateSkipped(string handler, EventDelivery delivery) => Duplicates.Enqueue(delivery);

    void IEventingProbe.Failed(string handler, EventDelivery delivery, bool retryable, string reason) => Failures.Enqueue((delivery, retryable, reason));

    void IEventingProbe.Pruned(string handler, int rows) => Interlocked.Add(ref _pruned, rows);
}

/// <summary>Creates a test module's database when the host starts (the test modules have no migrations).</summary>
internal sealed class TestDatabaseCreator<TContext>(IServiceProvider services) : IHostedService
    where TContext : DbContext
{
    public async Task StartAsync(CancellationToken cancellationToken)
    {
        await using var scope = services.CreateAsyncScope();
        await scope.ServiceProvider.GetRequiredService<TContext>().Database.EnsureCreatedAsync(cancellationToken);
    }

    public Task StopAsync(CancellationToken cancellationToken) => Task.CompletedTask;
}

internal sealed class EventsHostOptions
{
    public bool Producer { get; init; } = true;

    public bool Consumer { get; init; } = true;

    /// <summary>False: the outbox dispatcher does not run (the outbox fills, nothing is published).</summary>
    public bool Dispatcher { get; init; } = true;

    /// <summary>Also run the shipment handler (the mapping tests).</summary>
    public bool ShipmentHandler { get; init; }

    public RecordingProbe Probe { get; init; } = new();

    public TestHandlerBehaviour Behaviour { get; init; } = new();

    public IRetryJitter Jitter { get; init; } = FixedJitter.None;

    public IReadOnlyDictionary<string, string?> Settings { get; init; } = new Dictionary<string, string?>();

    public MessagingTestHost? Reuse { get; init; }

    public string? ContentRoot { get; init; }

    /// <summary>Wraps the broker's publisher (to fail publishes on purpose).</summary>
    public Func<IEventPublisher, IEventPublisher>? WrapPublisher { get; init; }

    /// <summary>Wraps the broker's subscriber (to drop acks on purpose).</summary>
    public Func<IEventSubscriber, IEventSubscriber>? WrapSubscriber { get; init; }

    /// <summary>More interceptors on both test modules' contexts (for example a SQL recorder).</summary>
    public IInterceptor[] ExtraInterceptors { get; init; } = [];
}

/// <summary>The Messaging module plus the test producer ("producer") and consumer ("consumer") modules, in one host.</summary>
internal static class EventsHost
{
    public const string ProducerModule = "producer";
    public const string ConsumerModule = "consumer";
    public const string Clerk = "test:clerk";

    /// <summary>The reserve-stock handler's queue and consumer group.</summary>
    public const string ReserveQueue = "consumer.reserve-stock";

    public static Task<MessagingTestHost> StartAsync(EventsHostOptions? options = null)
    {
        options ??= new EventsHostOptions();
        return MessagingTestHost.StartAsync(new MessagingTestHostOptions
        {
            Reuse = options.Reuse,
            ContentRoot = options.ContentRoot,
            Jitter = options.Jitter,
            Settings = options.Settings,
            Services = services => Configure(services, options),
        });
    }

    private static void Configure(IServiceCollection services, EventsHostOptions options)
    {
        services.AddSingleton<IEventingProbe>(options.Probe);
        services.AddSingleton(options.Behaviour);
        if (options.WrapPublisher is { } wrapPublisher)
            services.AddSingleton(sp => wrapPublisher(sp.GetRequiredService<EventBus>()));
        if (options.WrapSubscriber is { } wrapSubscriber)
            services.AddSingleton(sp => wrapSubscriber(sp.GetRequiredService<EventBus>()));

        if (options.Producer)
        {
            AddContext<TestProducerDbContext>(services, "producer.db", options.ExtraInterceptors);
            services.AddOutbox<TestProducerDbContext>(ProducerModule);
            if (!options.Dispatcher)
                services.Remove(services.Single(d => d.ServiceType == typeof(IHostedService) && d.ImplementationType == typeof(OutboxDispatcher<TestProducerDbContext>)));
        }

        if (options.Consumer)
        {
            AddContext<TestConsumerDbContext>(services, "consumer.db", options.ExtraInterceptors);
            services.AddEventHandler<TestConsumerDbContext, TestOrderPlaced, ReserveStockHandler>(ConsumerModule, ProducerModule);
            if (options.ShipmentHandler)
                services.AddEventHandler<TestConsumerDbContext, TestShipmentPlanned, RecordShipmentHandler>(ConsumerModule, ProducerModule);
        }
    }

    private static void AddContext<TContext>(IServiceCollection services, string file, IInterceptor[] extra)
        where TContext : DbContext
    {
        services.AddDbContext<TContext>((sp, o) =>
        {
            var path = Path.Combine(sp.GetRequiredService<IHostEnvironment>().ContentRootPath, file);
            o.UseSqlite(new SqliteConnectionStringBuilder { DataSource = path, Pooling = false }.ToString())
                .AddInterceptors(sp.GetRequiredService<ChangeLogInterceptor>())
                .AddInterceptors(extra);
        });
        services.AddHostedService<TestDatabaseCreator<TContext>>();
    }

    /// <summary>Places an order and raises its event in one SaveChanges; returns the event's message id.</summary>
    public static async Task<Guid> PlaceOrderAsync(this MessagingTestHost host, Guid orderId, string sku, int quantity, bool newOrder = true)
    {
        await using var scope = host.Scope(Clerk);
        var db = scope.Get<TestProducerDbContext>();
        if (newOrder)
            db.Orders.Add(new TestOrder { Id = orderId, Sku = sku, Quantity = quantity });
        var id = await scope.Get<OutboxWriter<TestProducerDbContext>>().AddAsync(new TestOrderPlaced(orderId, sku, quantity));
        await db.SaveChangesAsync();
        return id;
    }

    public static async Task<T> ProducerAsync<T>(this MessagingTestHost host, Func<TestProducerDbContext, Task<T>> query)
    {
        await using var scope = host.Scope();
        return await query(scope.Get<TestProducerDbContext>());
    }

    public static async Task<T> ConsumerAsync<T>(this MessagingTestHost host, Func<TestConsumerDbContext, Task<T>> query)
    {
        await using var scope = host.Scope();
        return await query(scope.Get<TestConsumerDbContext>());
    }

    /// <summary>The producer's database read directly from its file (for a stopped host).</summary>
    public static async Task<T> ProducerFileAsync<T>(string contentRoot, Func<TestProducerDbContext, Task<T>> query)
    {
        var options = new DbContextOptionsBuilder<TestProducerDbContext>()
            .UseSqlite(new SqliteConnectionStringBuilder { DataSource = Path.Combine(contentRoot, "producer.db"), Pooling = false }.ToString())
            .Options;
        await using var db = new TestProducerDbContext(options);
        return await query(db);
    }

    /// <summary>The consumer's database read directly from its file (for a stopped host).</summary>
    public static async Task<T> ConsumerFileAsync<T>(string contentRoot, Func<TestConsumerDbContext, Task<T>> query)
    {
        var options = new DbContextOptionsBuilder<TestConsumerDbContext>()
            .UseSqlite(new SqliteConnectionStringBuilder { DataSource = Path.Combine(contentRoot, "consumer.db"), Pooling = false }.ToString())
            .Options;
        await using var db = new TestConsumerDbContext(options);
        return await query(db);
    }

    public static Task<int> OutboxCountAsync(this MessagingTestHost host) => host.ProducerAsync(db => db.Set<OutboxMessage>().CountAsync());

    public static Task<List<TestReceipt>> ReceiptsAsync(this MessagingTestHost host) => host.ConsumerAsync(db => db.Receipts.OrderBy(r => r.Ordinal).ToListAsync());

    public static Task<int> InboxCountAsync(this MessagingTestHost host) => host.ConsumerAsync(db => db.Set<InboxMessage>().CountAsync());

    public static OutboxDispatcher<TestProducerDbContext> Dispatcher(this MessagingTestHost host) =>
        host.Services.GetServices<IHostedService>().OfType<OutboxDispatcher<TestProducerDbContext>>().Single();

    public static InboxHandlerRunner<TestConsumerDbContext, TestOrderPlaced, ReserveStockHandler> ReserveRunner(this MessagingTestHost host) =>
        host.Services.GetServices<IHostedService>().OfType<InboxHandlerRunner<TestConsumerDbContext, TestOrderPlaced, ReserveStockHandler>>().Single();

    /// <summary>Waits (polling every 20 ms) until <paramref name="condition"/> holds; fails after <paramref name="seconds"/>.</summary>
    public static async Task EventuallyAsync(Func<Task<bool>> condition, string what, int seconds = 30)
    {
        var clock = Stopwatch.StartNew();
        while (!await condition())
        {
            if (clock.Elapsed > TimeSpan.FromSeconds(seconds))
                Assert.Fail($"Timed out after {seconds} s waiting for: {what}");
            await Task.Delay(20);
        }
    }

    public static Task EventuallyAsync(Func<bool> condition, string what, int seconds = 30) => EventuallyAsync(() => Task.FromResult(condition()), what, seconds);

    /// <summary>Every change of a module's context: table, operation, actor and correlation id.</summary>
    public static async Task<List<(string Table, string Operation, string Actor, string CorrelationId)>> ChangeRowsAsync<TContext>(this MessagingTestHost host)
        where TContext : ChangeLoggedDbContext
    {
        await using var scope = host.Scope();
        var db = scope.Get<TContext>();
        var rows = await (from c in db.Set<Change>()
                          join s in db.Set<ChangeSet>() on c.ChangeSetId equals s.Id
                          select new { c.TableName, c.Operation, s.Actor, s.CorrelationId }).ToListAsync();
        return [.. rows.Select(r => (r.TableName, r.Operation, r.Actor, r.CorrelationId))];
    }

    /// <summary>The rows of a change-logged table's changes of one operation (I, U or D).</summary>
    public static Task<int> ChangesAsync<TContext>(this MessagingTestHost host, string table, string operation)
        where TContext : ChangeLoggedDbContext
    {
        return Count();

        async Task<int> Count()
        {
            await using var scope = host.Scope();
            return await scope.Get<TContext>().Set<Change>().CountAsync(c => c.TableName == table && c.Operation == operation);
        }
    }
}

/// <summary>A publisher that fails on purpose for some events, then lets them through.</summary>
internal sealed class FailingPublisher(IEventPublisher inner, Func<OutgoingEvent, EventPublishError?> fail) : IEventPublisher
{
    public Task<Contracts.Result<EventPublished, EventPublishError>> PublishAsync(OutgoingEvent @event, CancellationToken cancellationToken = default) =>
        fail(@event) is { } error
            ? Task.FromResult(Contracts.Result<EventPublished, EventPublishError>.Failure(error))
            : inner.PublishAsync(@event, cancellationToken);
}

/// <summary>A subscriber whose subscriptions drop some acks on purpose (a crash between the commit and the ack).</summary>
internal sealed class AckDroppingSubscriber(IEventSubscriber inner, Func<EventDelivery, bool> drop) : IEventSubscriber
{
    public ConcurrentQueue<EventDelivery> Dropped { get; } = new();

    public bool ShouldDrop(EventDelivery delivery) => drop(delivery);

    public async Task<Contracts.Result<IEventSubscription, EventSubscribeError>> SubscribeAsync(EventSubscription subscription, CancellationToken cancellationToken = default)
    {
        var subscribed = await inner.SubscribeAsync(subscription, cancellationToken);
        return subscribed.IsFailure ? subscribed : Contracts.Result<IEventSubscription, EventSubscribeError>.Success(new Dropping(subscribed.Value, this));
    }

    private sealed class Dropping(IEventSubscription inner, AckDroppingSubscriber owner) : IEventSubscription
    {
        public Task<Contracts.Result<IReadOnlyList<EventDelivery>, EventSubscribeError>> PollAsync(int max, TimeSpan wait, CancellationToken cancellationToken = default) =>
            inner.PollAsync(max, wait, cancellationToken);

        public Task<Contracts.Result<bool, EventSubscribeError>> AckAsync(EventDelivery delivery, CancellationToken cancellationToken = default)
        {
            if (!owner.ShouldDrop(delivery))
                return inner.AckAsync(delivery, cancellationToken);
            owner.Dropped.Enqueue(delivery);
            return Task.FromResult(Contracts.Result<bool, EventSubscribeError>.Success(true));
        }

        public Task<Contracts.Result<bool, EventSubscribeError>> NackAsync(EventDelivery delivery, string reason, bool retryable, CancellationToken cancellationToken = default) =>
            inner.NackAsync(delivery, reason, retryable, cancellationToken);

        public Task<Contracts.Result<IReadOnlyList<RedeliverablePosition>, EventSubscribeError>> RedeliverableFromAsync(CancellationToken cancellationToken = default) =>
            inner.RedeliverableFromAsync(cancellationToken);

        public Task<Contracts.Result<TimeSpan, EventSubscribeError>> QueueRetentionAsync(CancellationToken cancellationToken = default) => inner.QueueRetentionAsync(cancellationToken);

        public ValueTask DisposeAsync() => inner.DisposeAsync();
    }
}

/// <summary>A subscriber that numbers each subscription (each handler instance) and records what each one was given.</summary>
internal sealed class InstanceRecordingSubscriber(IEventSubscriber inner) : IEventSubscriber
{
    private int _next;

    public ConcurrentDictionary<int, ConcurrentQueue<EventDelivery>> ByInstance { get; } = new();

    public async Task<Contracts.Result<IEventSubscription, EventSubscribeError>> SubscribeAsync(EventSubscription subscription, CancellationToken cancellationToken = default)
    {
        var subscribed = await inner.SubscribeAsync(subscription, cancellationToken);
        if (subscribed.IsFailure)
            return subscribed;
        var deliveries = ByInstance.GetOrAdd(Interlocked.Increment(ref _next), _ => new ConcurrentQueue<EventDelivery>());
        return Contracts.Result<IEventSubscription, EventSubscribeError>.Success(new Recording(subscribed.Value, deliveries));
    }

    private sealed class Recording(IEventSubscription inner, ConcurrentQueue<EventDelivery> deliveries) : IEventSubscription
    {
        public async Task<Contracts.Result<IReadOnlyList<EventDelivery>, EventSubscribeError>> PollAsync(int max, TimeSpan wait, CancellationToken cancellationToken = default)
        {
            var polled = await inner.PollAsync(max, wait, cancellationToken);
            if (polled.IsSuccess)
            {
                foreach (var delivery in polled.Value)
                    deliveries.Enqueue(delivery);
            }

            return polled;
        }

        public Task<Contracts.Result<bool, EventSubscribeError>> AckAsync(EventDelivery delivery, CancellationToken cancellationToken = default) => inner.AckAsync(delivery, cancellationToken);

        public Task<Contracts.Result<bool, EventSubscribeError>> NackAsync(EventDelivery delivery, string reason, bool retryable, CancellationToken cancellationToken = default) =>
            inner.NackAsync(delivery, reason, retryable, cancellationToken);

        public Task<Contracts.Result<IReadOnlyList<RedeliverablePosition>, EventSubscribeError>> RedeliverableFromAsync(CancellationToken cancellationToken = default) =>
            inner.RedeliverableFromAsync(cancellationToken);

        public Task<Contracts.Result<TimeSpan, EventSubscribeError>> QueueRetentionAsync(CancellationToken cancellationToken = default) => inner.QueueRetentionAsync(cancellationToken);

        public ValueTask DisposeAsync() => inner.DisposeAsync();
    }
}
