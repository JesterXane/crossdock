using System.Collections.Concurrent;
using Crossdock.Wire.Events;
using Crossdock.Wire.Requests;
using Crossdock.Wire;
using Crossdock.Eventing;
using Crossdock.Eventing.Inbox;
using Crossdock.Eventing.Outbox;
using Crossdock.Infrastructure.ChangeLog;
using Crossdock.Infrastructure.Normalization;
using Crossdock.Messaging.Groups;
using Crossdock.Messaging.Groups.DeadLetters;
using Microsoft.Data.Sqlite;
using Microsoft.EntityFrameworkCore;
using Microsoft.Extensions.DependencyInjection;
using Microsoft.Extensions.Hosting;

namespace Crossdock.Messaging.Demo.Scenarios;

// ---- The demo's two modules (demo data): "orders" raises OrderPlaced through its outbox; "warehouse" reserves stock. ----

/// <summary>An order was placed (demo data): the order (its aggregate), a SKU and a quantity.</summary>
public sealed record OrderPlaced([property: WireField(1)] Guid AggregateId, [property: WireField(2)] string Sku, [property: WireField(3)] int Quantity) : IEvent
{
    public static string WireName => "demo.order-placed";

    public static ushort WireVersion => 1;

    public static string AggregateType => "order";
}

internal sealed class DemoOrder
{
    public Guid Id { get; set; }

    public string Sku { get; set; } = "";

    public int Quantity { get; set; }
}

/// <summary>The orders module of the demo: its orders and its outbox.</summary>
internal sealed class DemoOrdersDbContext(DbContextOptions<DemoOrdersDbContext> options) : ChangeLoggedDbContext(options)
{
    public const string Prefix = "orders_";

    public override string TablePrefix => Prefix;

    public DbSet<DemoOrder> Orders => Set<DemoOrder>();

    protected override void OnModelCreating(ModelBuilder modelBuilder)
    {
        base.OnModelCreating(modelBuilder);
        modelBuilder.Entity<DemoOrder>(b =>
        {
            b.ToTable(Prefix + "orders");
            b.HasKey(e => e.Id);
            b.Property(e => e.Id).ValueGeneratedNever();
            b.HasFunctionalDependency(e => e.Id, e => new { e.Sku, e.Quantity });
        });
        modelBuilder.ApplyOutbox(Prefix);
        modelBuilder.OutboxEvent<OrderPlaced>();
    }
}

internal sealed class DemoReservation
{
    public string Sku { get; set; } = "";

    public int Reserved { get; set; }
}

/// <summary>The warehouse module of the demo: reserved stock per SKU and its inbox.</summary>
internal sealed class DemoWarehouseDbContext(DbContextOptions<DemoWarehouseDbContext> options) : ChangeLoggedDbContext(options)
{
    public const string Prefix = "warehouse_";

    public override string TablePrefix => Prefix;

    public DbSet<DemoReservation> Reservations => Set<DemoReservation>();

    protected override void OnModelCreating(ModelBuilder modelBuilder)
    {
        base.OnModelCreating(modelBuilder);
        modelBuilder.Entity<DemoReservation>(b =>
        {
            b.ToTable(Prefix + "reservations");
            b.HasKey(e => e.Sku);
            b.HasFunctionalDependency(e => e.Sku, e => e.Reserved);
        });
        modelBuilder.ApplyInbox(Prefix);
    }
}

/// <summary>What the reserve-stock handler does in a scenario.</summary>
internal sealed class DemoWarehouseRules
{
    /// <summary>SKUs the handler cannot reserve (it throws).</summary>
    public HashSet<string> Broken { get; } = new(StringComparer.Ordinal);
}

/// <summary>Reserves stock for each order. On its own it is not idempotent (it adds), so a second run would show.</summary>
internal sealed class ReserveStock(DemoWarehouseDbContext db, DemoWarehouseRules rules) : IEventHandler<OrderPlaced>
{
    public static string HandlerName => "reserve-stock";

    public async Task HandleAsync(OrderPlaced @event, EventContext context, CancellationToken cancellationToken)
    {
        if (rules.Broken.Contains(@event.Sku))
            throw new InvalidOperationException($"no bin is set up for {@event.Sku}");
        var reservation = await db.Reservations.FindAsync([@event.Sku], cancellationToken);
        if (reservation is null)
            db.Reservations.Add(new DemoReservation { Sku = @event.Sku, Reserved = @event.Quantity });
        else
            reservation.Reserved += @event.Quantity;
    }
}

/// <summary>Watches the outbox dispatcher and the handler; can hold a publish back.</summary>
internal sealed class DemoEventingProbe : IEventingProbe
{
    public ConcurrentQueue<OutgoingEvent> Published { get; } = new();

    public ConcurrentQueue<EventDelivery> Handled { get; } = new();

    public ConcurrentQueue<EventDelivery> Duplicates { get; } = new();

    public ConcurrentQueue<(EventDelivery Delivery, bool Retryable, string Reason)> Failures { get; } = new();

    public TaskCompletionSource Reached { get; } = new(TaskCreationOptions.RunContinuationsAsynchronously);

    /// <summary>True: the dispatcher stops before its first publish (until the host stops).</summary>
    public bool HoldPublishes { get; init; }

    public async Task BeforePublishAsync(string module, OutgoingEvent @event, CancellationToken cancellationToken)
    {
        Reached.TrySetResult();
        if (HoldPublishes)
            await Task.Delay(Timeout.Infinite, cancellationToken);
    }

    void IEventingProbe.Published(string module, OutgoingEvent @event, EventPublished result) => Published.Enqueue(@event);

    void IEventingProbe.Handled(string handler, EventDelivery delivery) => Handled.Enqueue(delivery);

    void IEventingProbe.DuplicateSkipped(string handler, EventDelivery delivery) => Duplicates.Enqueue(delivery);

    void IEventingProbe.Failed(string handler, EventDelivery delivery, bool retryable, string reason) => Failures.Enqueue((delivery, retryable, reason));
}

/// <summary>Creates a demo module's database when the host starts (the demo modules have no migrations).</summary>
internal sealed class DemoDatabaseCreator<TContext>(IServiceProvider services) : IHostedService
    where TContext : DbContext
{
    public async Task StartAsync(CancellationToken cancellationToken)
    {
        await using var scope = services.CreateAsyncScope();
        await scope.ServiceProvider.GetRequiredService<TContext>().Database.EnsureCreatedAsync(cancellationToken);
    }

    public Task StopAsync(CancellationToken cancellationToken) => Task.CompletedTask;
}

/// <summary>What the outbox-restart scenario found.</summary>
internal sealed record OutboxRestartOutcome(int OutboxRowsAtStop, int ReservedAtStop, int DeliveredAfterRestart, int Reserved, int OutboxRowsAfter, int InboxRows);

/// <summary>What the outbox-duplicate scenario found.</summary>
internal sealed record OutboxDuplicateOutcome(int Deliveries, int Handled, int Skipped, bool SameMessageId, int Reserved, int InboxRows);

/// <summary>What the outbox-poison scenario found.</summary>
internal sealed record OutboxPoisonOutcome(IReadOnlyList<int> FailedAttempts, string? LetterReason, int LetterAttempts, string? LetterDetail, int HealthyReserved, int PoisonReserved);

/// <summary>What the outbox-rollback scenario found.</summary>
internal sealed record OutboxRollbackOutcome(int OrdersAfterRollback, int OutboxRowsAfterRollback, int PublishedByPass, int Published, int Handled, string? HandledSku);

/// <summary>Shared pieces of the MSG 9 scenarios.</summary>
internal static class OutboxDemo
{
    public const string Orders = "orders";
    public const string Warehouse = "warehouse";
    public const string Queue = "warehouse.reserve-stock";
    public const string Clerk = "demo:order-clerk";

    public static Task<DemoBroker> StartAsync(
        string directory, DemoEventingProbe probe, DemoWarehouseRules? rules = null, bool orders = true, bool warehouse = true, TimeProvider? clock = null,
        Crossdock.Resilience.IJitterSource? jitter = null) =>
        DemoBroker.StartAsync(directory, clock, jitter, services =>
        {
            services.AddSingleton<IEventingProbe>(probe);
            services.AddSingleton(rules ?? new DemoWarehouseRules());
            if (orders)
            {
                AddContext<DemoOrdersDbContext>(services, directory, "orders.db");
                services.AddOutbox<DemoOrdersDbContext>(Orders);
            }

            if (warehouse)
            {
                AddContext<DemoWarehouseDbContext>(services, directory, "warehouse.db");
                services.AddEventHandler<DemoWarehouseDbContext, OrderPlaced, ReserveStock>(Warehouse, Orders);
            }
        });

    private static void AddContext<TContext>(IServiceCollection services, string directory, string file)
        where TContext : DbContext
    {
        services.AddDbContext<TContext>((sp, o) => o.UseSqlite(Connection(directory, file)).AddInterceptors(sp.GetRequiredService<ChangeLogInterceptor>()));
        services.AddHostedService<DemoDatabaseCreator<TContext>>();
    }

    private static string Connection(string directory, string file) => new SqliteConnectionStringBuilder { DataSource = Path.Combine(directory, file), Pooling = false }.ToString();

    /// <summary>Places an order and raises OrderPlaced in the same SaveChanges (one transaction); returns the event's id.</summary>
    public static async Task<Guid> PlaceOrderAsync(DemoBroker demo, Guid order, string sku, int quantity)
    {
        await using var scope = demo.Get<IServiceProvider>().CreateAsyncScope();
        scope.ServiceProvider.GetRequiredService<ActorContext>().Set(Clerk);
        var db = scope.ServiceProvider.GetRequiredService<DemoOrdersDbContext>();
        db.Orders.Add(new DemoOrder { Id = order, Sku = sku, Quantity = quantity });
        var id = await scope.ServiceProvider.GetRequiredService<OutboxWriter<DemoOrdersDbContext>>().AddAsync(new OrderPlaced(order, sku, quantity));
        await db.SaveChangesAsync();
        return id;
    }

    public static async Task<T> OrdersAsync<T>(string directory, Func<DemoOrdersDbContext, Task<T>> query)
    {
        await using var db = new DemoOrdersDbContext(new DbContextOptionsBuilder<DemoOrdersDbContext>().UseSqlite(Connection(directory, "orders.db")).Options);
        return await query(db);
    }

    public static async Task<T> WarehouseAsync<T>(string directory, Func<DemoWarehouseDbContext, Task<T>> query)
    {
        await using var db = new DemoWarehouseDbContext(new DbContextOptionsBuilder<DemoWarehouseDbContext>().UseSqlite(Connection(directory, "warehouse.db")).Options);
        return await query(db);
    }

    public static Task<int> OutboxRowsAsync(string directory) => OrdersAsync(directory, db => db.Set<OutboxMessage>().CountAsync());

    public static Task<int> InboxRowsAsync(string directory) => WarehouseAsync(directory, db => db.Set<InboxMessage>().CountAsync());

    public static Task<int> ReservedAsync(string directory, string sku) =>
        WarehouseAsync(directory, async db => (await db.Reservations.FindAsync(sku))?.Reserved ?? 0);

    /// <summary>Waits until the handler's queue is bound to the event (the handler has subscribed).</summary>
    public static Task SubscribedAsync(DemoBroker demo) =>
        UntilAsync(async () => await demo.Exchanges.GetStateAsync(Orders + ".events") is { } state
            && (await demo.Exchanges.ResolveAsync(state, OrderPlaced.WireName, [])).Count > 0, "the handler subscribed");

    /// <summary>Waits (real time, checking every 10 ms, at most 30 s) for something the background services do.</summary>
    public static async Task UntilAsync(Func<Task<bool>> condition, string what, Action? step = null)
    {
        var started = Environment.TickCount64;
        while (!await condition())
        {
            if (Environment.TickCount64 - started > 30_000)
                throw new TimeoutException("The demo timed out waiting for: " + what);
            step?.Invoke();
            await Task.Delay(10);
        }
    }

    public static Task UntilAsync(Func<bool> condition, string what, Action? step = null) => UntilAsync(() => Task.FromResult(condition()), what, step);

    public static string Short(Guid id) => id.ToString("N")[^8..];
}

/// <summary>
/// The app stops after an order and its event are committed, before the dispatcher publishes the event. The event waits in
/// the outbox table (it is part of the same transaction as the order) and is delivered once the app starts again.
/// </summary>
internal sealed class OutboxRestartScenario(Narrator narrator, string directory)
{
    public async Task<OutboxRestartOutcome> RunAsync()
    {
        var n = narrator;
        n.Title("Outbox: an event committed before a stop is delivered after the restart");
        var order = Guid.CreateVersion7();

        n.Step("The orders module places order " + OutboxDemo.Short(order) + " (SKU-0042 x5) and raises OrderPlaced in the same transaction");
        var probe = new DemoEventingProbe { HoldPublishes = true };
        var demo = await OutboxDemo.StartAsync(directory, probe);
        await OutboxDemo.SubscribedAsync(demo);
        var messageId = await OutboxDemo.PlaceOrderAsync(demo, order, "SKU-0042", 5);
        await probe.Reached.Task.WaitAsync(TimeSpan.FromSeconds(30));
        n.Data($"orders_orders           1 row   order {OutboxDemo.Short(order)}");
        n.Data($"orders_outbox_messages  1 row   event {OutboxDemo.Short(messageId)}  demo.order-placed  aggregate {OutboxDemo.Short(order)}  sequence 1");
        n.Say("The dispatcher has picked the event up; the app stops before it publishes it.");

        n.Step("The app stops");
        await demo.DisposeAsync();
        var waiting = await OutboxDemo.OutboxRowsAsync(directory);
        var reservedAtStop = await OutboxDemo.ReservedAsync(directory, "SKU-0042");
        n.Data($"outbox rows waiting: {waiting}   warehouse reserved for SKU-0042: {reservedAtStop}");
        n.Say("Nothing was published, but nothing is lost: the event is a row in the orders database, committed with the order.");

        n.Step("The app starts again");
        var after = new DemoEventingProbe();
        await using (var restarted = await OutboxDemo.StartAsync(directory, after))
        {
            await OutboxDemo.UntilAsync(async () => after.Handled.Count == 1 && await OutboxDemo.OutboxRowsAsync(directory) == 0, "the event handled after the restart");
        }

        var reserved = await OutboxDemo.ReservedAsync(directory, "SKU-0042");
        var outboxAfter = await OutboxDemo.OutboxRowsAsync(directory);
        var inbox = await OutboxDemo.InboxRowsAsync(directory);
        n.Data($"delivered: {after.Handled.Count}   warehouse reserved for SKU-0042: {reserved}   outbox rows: {outboxAfter}   inbox rows: {inbox}");
        if (after.Handled.Count == 1 && reserved == 5 && outboxAfter == 0 && waiting == 1)
            n.Good("The event waited in the outbox through the stop and was delivered once after the restart.");
        else
            n.Bad("The event was not delivered exactly once after the restart.");
        return new OutboxRestartOutcome(waiting, reservedAtStop, after.Handled.Count, reserved, outboxAfter, inbox);
    }
}

/// <summary>
/// The broker gets the same event twice (as after a crash between the publish and the outbox delete). The warehouse's inbox
/// remembers the event's id, so the second copy is skipped and acked: the stock is reserved once.
/// </summary>
internal sealed class OutboxDuplicateScenario(Narrator narrator, string directory)
{
    public async Task<OutboxDuplicateOutcome> RunAsync()
    {
        var n = narrator;
        n.Title("Inbox: the same event delivered twice has its effect once");
        var probe = new DemoEventingProbe();
        await using var demo = await OutboxDemo.StartAsync(directory, probe);
        await OutboxDemo.SubscribedAsync(demo);
        var order = Guid.CreateVersion7();

        n.Step("Order " + OutboxDemo.Short(order) + " (SKU-0007 x3) is placed; the warehouse handles OrderPlaced");
        var messageId = await OutboxDemo.PlaceOrderAsync(demo, order, "SKU-0007", 3);
        await OutboxDemo.UntilAsync(() => probe.Handled.Count == 1, "the first delivery handled");
        n.Data($"delivery 1  event {OutboxDemo.Short(messageId)}  handled    reserved SKU-0007: {await OutboxDemo.ReservedAsync(directory, "SKU-0007")}");

        n.Step("The broker gets the very same event again (same message id)");
        n.Say("This is what a crash between the publish and the delete of the outbox row causes: at-least-once delivery.");
        var again = await demo.Get<IEventPublisher>().PublishAsync(probe.Published.Single());
        if (again.IsFailure)
            throw new InvalidOperationException(again.Error.Message);
        await OutboxDemo.UntilAsync(() => probe.Duplicates.Count == 1, "the second delivery skipped");
        var duplicate = probe.Duplicates.Single();
        n.Data($"delivery 2  event {OutboxDemo.Short(duplicate.MessageId)}  skipped    (inbox already has handler reserve-stock + this id)");

        var reserved = await OutboxDemo.ReservedAsync(directory, "SKU-0007");
        var inbox = await OutboxDemo.InboxRowsAsync(directory);
        n.Data($"reserved SKU-0007: {reserved}   inbox rows: {inbox}");
        if (reserved == 3 && probe.Handled.Count == 1 && duplicate.MessageId == messageId)
            n.Good("Two deliveries, one effect: the stock was reserved once (3, not 6).");
        else
            n.Bad("The duplicate changed the stock.");
        return new OutboxDuplicateOutcome(2, probe.Handled.Count, probe.Duplicates.Count, duplicate.MessageId == messageId, reserved, inbox);
    }
}

/// <summary>
/// A handler that fails every time: each failure rolls back the handler's transaction and the delivery is retried with
/// MSG 5's backoff (1, 2, 4 and 8 s); after the 5th failure the event is in the handler's dead-letter queue. Another order
/// is handled meanwhile. Runs on a simulated clock, so the 15 s of backoff take no real time.
/// </summary>
internal sealed class OutboxPoisonScenario(Narrator narrator, string directory)
{
    private readonly SimulatedClock _clock = new(new DateTimeOffset(2026, 12, 7, 9, 0, 0, TimeSpan.Zero));

    public async Task<OutboxPoisonOutcome> RunAsync()
    {
        var n = narrator;
        n.Title("Inbox: a handler that fails 5 times puts the event in its dead-letter queue");
        var probe = new DemoEventingProbe();
        var rules = new DemoWarehouseRules();
        rules.Broken.Add("SKU-0666");
        await using var demo = await OutboxDemo.StartAsync(directory, probe, rules, clock: _clock, jitter: new SeededJitter(9));
        void Tick() => _clock.Advance(TimeSpan.FromMilliseconds(50));
        await OutboxDemo.UntilAsync(async () => await demo.Exchanges.GetStateAsync(OutboxDemo.Orders + ".events") is { } state
            && (await demo.Exchanges.ResolveAsync(state, OrderPlaced.WireName, [])).Count > 0, "the handler subscribed", Tick);

        n.Step("Two orders: SKU-0666 (the warehouse has no bin for it) and SKU-0001");
        var poison = Guid.CreateVersion7();
        var healthy = Guid.CreateVersion7();
        await OutboxDemo.PlaceOrderAsync(demo, poison, "SKU-0666", 1);
        await OutboxDemo.PlaceOrderAsync(demo, healthy, "SKU-0001", 4);

        n.Step("The handler runs; each failure rolls back and the event is retried");
        await OutboxDemo.UntilAsync(async () => probe.Failures.Count == 5 && (await LettersAsync(demo)).Count == 1 && probe.Handled.Count == 1, "five failures and the letter", Tick);
        foreach (var (delivery, _, failure) in probe.Failures)
            n.Data($"attempt {delivery.Attempt}  failed  {failure}");

        n.Step($"The dead-letter queue of \"{OutboxDemo.Queue}\"");
        var letter = (await LettersAsync(demo)).Single();
        var reason = letter.Reason == FailureKind.Nack ? "NACK" : letter.Reason.ToString().ToUpperInvariant();
        n.Data($"reason {reason}   attempts {letter.Attempts}   detail \"{letter.Detail}\"");
        var healthyReserved = await OutboxDemo.ReservedAsync(directory, "SKU-0001");
        var poisonReserved = await OutboxDemo.ReservedAsync(directory, "SKU-0666");
        n.Data($"reserved SKU-0001: {healthyReserved}   reserved SKU-0666: {poisonReserved}");
        var attempts = probe.Failures.Select(f => f.Delivery.Attempt).ToList();
        if (attempts.SequenceEqual([1, 2, 3, 4, 5]) && letter.Attempts == 5 && healthyReserved == 4 && poisonReserved == 0)
            n.Good("After 5 failed attempts the event is in the dead-letter queue, nothing of it was kept, and the other order went through.");
        else
            n.Bad("The failing event did not end in the dead-letter queue after 5 attempts.");
        return new OutboxPoisonOutcome(attempts, reason, letter.Attempts, letter.Detail, healthyReserved, poisonReserved);
    }

    private static async Task<IReadOnlyList<DeadLetter>> LettersAsync(DemoBroker demo)
    {
        await using var scope = demo.Get<IServiceProvider>().CreateAsyncScope();
        scope.ServiceProvider.GetRequiredService<ActorContext>().Set("demo:operator");
        var listed = await scope.ServiceProvider.GetRequiredService<DeadLetterCommands>().HandleAsync(new ListDeadLetters(OutboxDemo.Queue, DeadLetterTarget.Queue(OutboxDemo.Queue)));
        return listed.IsSuccess ? listed.Value : [];
    }
}

/// <summary>
/// An order and its event are written in a transaction that rolls back: neither exists, so there is nothing to publish.
/// A committed order afterwards is delivered as usual.
/// </summary>
internal sealed class OutboxRollbackScenario(Narrator narrator, string directory)
{
    public async Task<OutboxRollbackOutcome> RunAsync()
    {
        var n = narrator;
        n.Title("Outbox: a rolled-back transaction publishes nothing");
        var probe = new DemoEventingProbe();
        await using var demo = await OutboxDemo.StartAsync(directory, probe);
        await OutboxDemo.SubscribedAsync(demo);

        n.Step("Order A (SKU-0100 x2) and its event are saved in a transaction, then the transaction rolls back");
        await using (var scope = demo.Get<IServiceProvider>().CreateAsyncScope())
        {
            scope.ServiceProvider.GetRequiredService<ActorContext>().Set(OutboxDemo.Clerk);
            var db = scope.ServiceProvider.GetRequiredService<DemoOrdersDbContext>();
            await using var transaction = await db.Database.BeginTransactionAsync();
            var order = Guid.CreateVersion7();
            db.Orders.Add(new DemoOrder { Id = order, Sku = "SKU-0100", Quantity = 2 });
            await scope.ServiceProvider.GetRequiredService<OutboxWriter<DemoOrdersDbContext>>().AddAsync(new OrderPlaced(order, "SKU-0100", 2));
            await db.SaveChangesAsync();
            n.Say("SaveChanges wrote the order and the outbox row inside the transaction; then something later in the unit of work fails.");
            await transaction.RollbackAsync();
        }

        var orders = await OutboxDemo.OrdersAsync(directory, db => db.Orders.CountAsync());
        var outbox = await OutboxDemo.OutboxRowsAsync(directory);
        var pass = await demo.Get<IServiceProvider>().GetServices<IHostedService>().OfType<OutboxDispatcher<DemoOrdersDbContext>>().Single().DispatchOnceAsync();
        n.Data($"orders: {orders}   outbox rows: {outbox}   published by a dispatcher pass: {pass}");

        n.Step("Order B (SKU-0200 x1) is committed");
        await OutboxDemo.PlaceOrderAsync(demo, Guid.CreateVersion7(), "SKU-0200", 1);
        await OutboxDemo.UntilAsync(() => probe.Handled.Count == 1, "order B handled");
        var handledSku = await OutboxDemo.WarehouseAsync(directory, db => db.Reservations.Select(r => r.Sku).SingleAsync());
        n.Data($"published: {probe.Published.Count}   handled by the warehouse: {probe.Handled.Count} ({handledSku})");
        if (orders == 0 && outbox == 0 && pass == 0 && probe.Published.Count == 1 && handledSku == "SKU-0200")
            n.Good("The rolled-back order left no event to publish; only the committed order reached the warehouse.");
        else
            n.Bad("Something from the rolled-back transaction was published.");
        return new OutboxRollbackOutcome(orders, outbox, pass, probe.Published.Count, probe.Handled.Count, handledSku);
    }
}
