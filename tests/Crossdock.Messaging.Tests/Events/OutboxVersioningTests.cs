using System.Collections.Concurrent;
using Crossdock.Wire.Events;
using Crossdock.Wire.Requests;
using Crossdock.Wire;
using Crossdock.Eventing;
using Crossdock.Eventing.Outbox;
using Crossdock.Eventing.Wire;
using Crossdock.Infrastructure.ChangeLog;
using Crossdock.Infrastructure.Normalization;
using Crossdock.Messaging.Events;
using Crossdock.Tests;
using Microsoft.Data.Sqlite;
using Microsoft.EntityFrameworkCore;
using Microsoft.EntityFrameworkCore.Infrastructure;
using Microsoft.EntityFrameworkCore.Metadata;
using Microsoft.Extensions.DependencyInjection;
using Microsoft.Extensions.Hosting;
using static Crossdock.Messaging.Tests.Events.EventsHost;

namespace Crossdock.Messaging.Tests.Events;

/// <summary>
/// Event versions in the outbox: each version has tables of its own (<c>outbox_event_&lt;name&gt;_v&lt;N&gt;</c>); a module maps
/// the version it writes with <c>OutboxEvent&lt;T&gt;()</c> and keeps an older one mapped with <c>OutboxEventDraining&lt;T&gt;()</c>
/// until its rows drain; the dispatcher publishes each row as the version it was written as, and the consumer reads it
/// through the MSG 8 upgraders. Also: the writer and the dispatcher use the prefix the outbox was mapped with.
/// </summary>
public sealed class OutboxVersioningTests
{
    private const string Pricing = "pricing";

    static OutboxVersioningTests() =>
        WireMessages.RegisterUpgrade<TestPriceSetV1, TestPriceSet>(v1 => new TestPriceSet(v1.AggregateId, v1.Cents / 100m, "GBP"));

    [Fact]
    public async Task A_v1_event_written_before_the_v2_deploy_is_published_as_v1_and_handled_as_v2_through_the_upgrader()
    {
        var old = new TestPriceSetV1(Guid.CreateVersion7(), 1999);
        var host = await StartAsync<PriceProducerV1DbContext>(null, dispatcher: false, consumer: false, new RecordingProbe(), new PriceInbox());
        await using (var scope = host.Scope(Clerk))
        {
            await scope.Get<OutboxWriter<PriceProducerV1DbContext>>().AddAsync(old);
            await scope.Get<PriceProducerV1DbContext>().SaveChangesAsync();
        }

        Assert.Equal(1, await host.RowsAsync<PriceProducerV1DbContext>("tprice_outbox_event_test_price_set_v1"));
        await host.StopAsync();

        // The v2 deploy: v2 is the current version, v1 stays mapped while its row drains.
        var probe = new RecordingProbe();
        var inbox = new PriceInbox();
        try
        {
            await using var upgraded = await StartAsync<PriceProducerV2DbContext>(host, dispatcher: true, consumer: true, probe, inbox);
            var current = new TestPriceSet(Guid.CreateVersion7(), 5.25m, "EUR");
            await using (var scope = upgraded.Scope(Clerk))
            {
                await scope.Get<OutboxWriter<PriceProducerV2DbContext>>().AddAsync(current);
                await scope.Get<PriceProducerV2DbContext>().SaveChangesAsync();
            }

            await EventuallyAsync(() => inbox.Received.Count == 2, "both events handled");
            Assert.Equal(WireMessages.Encode(old), probe.Published.Single(e => e.AggregateId == old.AggregateId).Payload); // published as written: v1
            Assert.Equal(WireMessages.Encode(current), probe.Published.Single(e => e.AggregateId == current.AggregateId).Payload);
            Assert.Equal(new TestPriceSet(old.AggregateId, 19.99m, "GBP"), inbox.Received.Single(e => e.AggregateId == old.AggregateId)); // upgraded on the way in
            Assert.Equal(current, inbox.Received.Single(e => e.AggregateId == current.AggregateId));

            await EventuallyAsync(async () => await upgraded.RowsAsync<PriceProducerV2DbContext>("tprice_outbox_messages") == 0, "the outbox drained");
            Assert.Equal(0, await upgraded.RowsAsync<PriceProducerV2DbContext>("tprice_outbox_event_test_price_set_v1"));
        }
        finally
        {
            await host.DisposeAsync();
        }
    }

    [Fact]
    public async Task The_writer_refuses_a_version_that_is_only_drained()
    {
        await using var host = await StartAsync<PriceProducerV2DbContext>(null, dispatcher: false, consumer: false, new RecordingProbe(), new PriceInbox());
        await using var scope = host.Scope(Clerk);
        var refused = await Assert.ThrowsAsync<InvalidOperationException>(() => scope.Get<OutboxWriter<PriceProducerV2DbContext>>().AddAsync(new TestPriceSetV1(Guid.CreateVersion7(), 1)));
        Assert.Contains("only to drain it", refused.Message, StringComparison.Ordinal);
    }

    [Fact]
    public void Each_version_has_its_own_tables_and_a_model_has_one_current_version_per_event_with_only_older_versions_draining()
    {
        Assert.Equal("outbox_event_test_price_set_v1", EventLayout.For<TestPriceSetV1>().EventTable.Name);
        Assert.Equal("outbox_event_test_price_set_v2", EventLayout.For<TestPriceSet>().EventTable.Name);

        using var v2 = new PriceProducerV2DbContext(Options<PriceProducerV2DbContext>());
        var model = v2.GetService<IDesignTimeModel>().Model;
        Assert.Empty(NormalizationRules.Check(model));
        Assert.Equal(
            [("tprice_outbox_event_test_price_set_v1", true), ("tprice_outbox_event_test_price_set_v2", false)],
            model.GetEntityTypes().Where(e => e.FindAnnotation(EventingModel.EventDrainingAnnotation) is not null)
                .Select(e => (e.GetTableName()!, (bool)e.FindAnnotation(EventingModel.EventDrainingAnnotation)!.Value!)).OrderBy(t => t.Item1));

        using var twoCurrent = new TwoCurrentVersionsDbContext(Options<TwoCurrentVersionsDbContext>());
        Assert.Contains("already has v1 as its current version", Innermost(Assert.ThrowsAny<Exception>(() => twoCurrent.Model)).Message, StringComparison.Ordinal);
        using var newerDraining = new NewerDrainingDbContext(Options<NewerDrainingDbContext>());
        Assert.Contains("only older versions drain", Innermost(Assert.ThrowsAny<Exception>(() => newerDraining.Model)).Message, StringComparison.Ordinal);
    }

    [Fact]
    public async Task The_writer_and_the_dispatcher_use_the_prefix_the_outbox_was_mapped_with_not_the_contexts_own()
    {
        var published = new ConcurrentQueue<OutgoingEvent>();
        await using var host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions
        {
            Services = services =>
            {
                services.AddSingleton<IEventingProbe>(new RecordingProbe());
                services.AddSingleton<IEventPublisher>(sp => new FailingPublisher(sp.GetRequiredService<EventBus>(), e =>
                {
                    published.Enqueue(e);
                    return new EventPublishError(EventPublishErrorCode.Unavailable, "kept for the test");
                }));
                AddContext<OtherPrefixDbContext>(services, "other.db");
                services.AddOutbox<OtherPrefixDbContext>("other");
            },
        });
        var order = new TestOrderPlaced(Guid.CreateVersion7(), "SKU-1", 2);
        await using (var scope = host.Scope(Clerk))
        {
            await scope.Get<OutboxWriter<OtherPrefixDbContext>>().AddAsync(order);
            await scope.Get<OtherPrefixDbContext>().SaveChangesAsync();
        }

        Assert.Equal(1, await host.RowsAsync<OtherPrefixDbContext>("toutbox_outbox_event_test_order_placed_v1"));
        await EventuallyAsync(() => !published.IsEmpty, "the event read back and published");
        Assert.Equal(WireMessages.Encode(order), published.First().Payload);
    }

    // ---- Hosts and contexts ----

    private static Task<MessagingTestHost> StartAsync<TProducer>(MessagingTestHost? reuse, bool dispatcher, bool consumer, RecordingProbe probe, PriceInbox inbox)
        where TProducer : ChangeLoggedDbContext =>
        MessagingTestHost.StartAsync(new MessagingTestHostOptions
        {
            Reuse = reuse,
            Services = services =>
            {
                services.AddSingleton<IEventingProbe>(probe);
                services.AddSingleton(inbox);

                // The test modules have no migrations: the database is created once with the v2 deploy's schema (both versions' tables).
                AddContext<PriceProducerV2DbContext>(services, "pricing.db");
                if (typeof(TProducer) != typeof(PriceProducerV2DbContext))
                    AddContext<TProducer>(services, "pricing.db");
                services.AddOutbox<TProducer>(Pricing);
                if (!dispatcher)
                    services.Remove(services.Single(d => d.ServiceType == typeof(IHostedService) && d.ImplementationType == typeof(OutboxDispatcher<TProducer>)));
                if (consumer)
                {
                    AddContext<TestConsumerDbContext>(services, "consumer.db");
                    services.AddEventHandler<TestConsumerDbContext, TestPriceSet, RecordPriceHandler>(ConsumerModule, Pricing);
                }
            },
        });

    private static void AddContext<TContext>(IServiceCollection services, string file)
        where TContext : DbContext
    {
        services.AddDbContext<TContext>((sp, o) => o
            .UseSqlite(new SqliteConnectionStringBuilder { DataSource = Path.Combine(sp.GetRequiredService<IHostEnvironment>().ContentRootPath, file), Pooling = false }.ToString())
            .AddInterceptors(sp.GetRequiredService<ChangeLogInterceptor>()));
        services.AddHostedService<TestDatabaseCreator<TContext>>();
    }

    private static DbContextOptions<TContext> Options<TContext>()
        where TContext : DbContext => new DbContextOptionsBuilder<TContext>().UseSqlite("Data Source=unused.db").Options;

    private static Exception Innermost(Exception e) => e.InnerException is { } inner ? Innermost(inner) : e;

    internal sealed class PriceInbox
    {
        public ConcurrentQueue<TestPriceSet> Received { get; } = new();
    }

    internal sealed class RecordPriceHandler(PriceInbox inbox) : IEventHandler<TestPriceSet>
    {
        public static string HandlerName => "record-price";

        public Task HandleAsync(TestPriceSet @event, EventContext context, CancellationToken cancellationToken)
        {
            inbox.Received.Enqueue(@event);
            return Task.CompletedTask;
        }
    }

    /// <summary>The pricing module before the v2 deploy: it writes v1.</summary>
    internal sealed class PriceProducerV1DbContext(DbContextOptions<PriceProducerV1DbContext> options) : ChangeLoggedDbContext(options)
    {
        public override string TablePrefix => "tprice_";

        protected override void OnModelCreating(ModelBuilder modelBuilder)
        {
            base.OnModelCreating(modelBuilder);
            modelBuilder.ApplyOutbox(TablePrefix);
            modelBuilder.OutboxEvent<TestPriceSetV1>();
        }
    }

    /// <summary>The pricing module after the v2 deploy: it writes v2 and drains v1.</summary>
    internal sealed class PriceProducerV2DbContext(DbContextOptions<PriceProducerV2DbContext> options) : ChangeLoggedDbContext(options)
    {
        public override string TablePrefix => "tprice_";

        protected override void OnModelCreating(ModelBuilder modelBuilder)
        {
            base.OnModelCreating(modelBuilder);
            modelBuilder.ApplyOutbox(TablePrefix);
            modelBuilder.OutboxEvent<TestPriceSet>();
            modelBuilder.OutboxEventDraining<TestPriceSetV1>();
        }
    }

    internal sealed class TwoCurrentVersionsDbContext(DbContextOptions<TwoCurrentVersionsDbContext> options) : ChangeLoggedDbContext(options)
    {
        public override string TablePrefix => "tbad_";

        protected override void OnModelCreating(ModelBuilder modelBuilder)
        {
            base.OnModelCreating(modelBuilder);
            modelBuilder.ApplyOutbox(TablePrefix);
            modelBuilder.OutboxEvent<TestPriceSetV1>();
            modelBuilder.OutboxEvent<TestPriceSet>();
        }
    }

    internal sealed class NewerDrainingDbContext(DbContextOptions<NewerDrainingDbContext> options) : ChangeLoggedDbContext(options)
    {
        public override string TablePrefix => "tbad_";

        protected override void OnModelCreating(ModelBuilder modelBuilder)
        {
            base.OnModelCreating(modelBuilder);
            modelBuilder.ApplyOutbox(TablePrefix);
            modelBuilder.OutboxEvent<TestPriceSetV1>();
            modelBuilder.OutboxEventDraining<TestPriceSet>();
        }
    }

    /// <summary>A context whose outbox tables have another prefix than its own (its change log's).</summary>
    internal sealed class OtherPrefixDbContext(DbContextOptions<OtherPrefixDbContext> options) : ChangeLoggedDbContext(options)
    {
        public override string TablePrefix => "tother_";

        protected override void OnModelCreating(ModelBuilder modelBuilder)
        {
            base.OnModelCreating(modelBuilder);
            modelBuilder.ApplyOutbox("toutbox_");
            modelBuilder.OutboxEvent<TestOrderPlaced>();
        }
    }
}

/// <summary>Version 1 of the price event: a price in whole cents.</summary>
public sealed record TestPriceSetV1([property: WireField(1)] Guid AggregateId, [property: WireField(2)] int Cents) : IEvent
{
    public static string WireName => "test.price-set";

    public static ushort WireVersion => 1;

    public static string AggregateType => "test-price";
}

/// <summary>Version 2 of the price event: an amount and its currency.</summary>
public sealed record TestPriceSet([property: WireField(1)] Guid AggregateId, [property: WireField(2)] decimal Amount, [property: WireField(3)] string Currency) : IEvent
{
    public static string WireName => "test.price-set";

    public static ushort WireVersion => 2;

    public static string AggregateType => "test-price";
}

internal static class OutboxTableRows
{
    /// <summary>How many rows an outbox table of the context has: an event table (a property bag) or the header table.</summary>
    public static async Task<int> RowsAsync<TContext>(this MessagingTestHost host, string table)
        where TContext : DbContext
    {
        await using var scope = host.Scope();
        var db = scope.Get<TContext>();
        var entity = db.Model.GetEntityTypes().Single(e => e.GetTableName() == table);
        if (entity.HasSharedClrType)
            return await db.Set<Dictionary<string, object>>(entity.Name).CountAsync();
        return entity.ClrType == typeof(OutboxMessage) ? await db.Set<OutboxMessage>().CountAsync() : throw new NotSupportedException(table);
    }
}
