using System.Net;
using System.Net.Sockets;
using Crossdock.Infrastructure.ChangeLog;
using Crossdock.Kernel;
using Crossdock.Sample.Contracts;
using Crossdock.Sample.Contracts.Wire;
using Microsoft.AspNetCore.Builder;
using Microsoft.AspNetCore.Hosting;
using Microsoft.AspNetCore.Server.Kestrel.Core;
using Microsoft.Data.Sqlite;
using Microsoft.EntityFrameworkCore;
using Microsoft.Extensions.DependencyInjection;
using Microsoft.Extensions.Logging;

namespace Crossdock.Rpc.Tests;

// ARCH 8 (JAM-675, decision 4): rule 7 across a hop, with test-only services and no business feature. The contract
// is the rpc/v1 golden sample's `Catalog`, whose `put` is an @command. The callee implements it over its own
// change-logged table; the caller is a scope with an actor and a correlation ID, as an Orders request would have.

/// <summary>The callee's row: one price, keyed by the command's idempotency key.</summary>
internal sealed class HopPrice
{
    public Guid Key { get; set; }

    public decimal Amount { get; set; }

    public string CurrencyCode { get; set; } = "";
}

/// <summary>The callee's module DbContext, with its own change-log tables (prefix <c>hop_</c>).</summary>
internal sealed class HopDbContext(DbContextOptions<HopDbContext> options) : ChangeLoggedDbContext(options)
{
    public override string TablePrefix => "hop_";

    public DbSet<HopPrice> Prices => Set<HopPrice>();

    protected override void OnModelCreating(ModelBuilder modelBuilder)
    {
        base.OnModelCreating(modelBuilder);
        modelBuilder.Entity<HopPrice>(e =>
        {
            e.ToTable("hop_price");
            e.HasKey(p => p.Key);
        });
    }
}

/// <summary>The callee: <c>put</c> stores the price, idempotently by key. Nothing else is called here.</summary>
internal sealed class HopCallee(HopDbContext db) : ICatalog
{
    public async Task<Result<Money, CatalogError>> PutAsync(IdempotencyKey key, Money money, CancellationToken cancellationToken = default)
    {
        if (await db.Prices.FindAsync([key.Value], cancellationToken) is null)
        {
            db.Prices.Add(new HopPrice { Key = key.Value, Amount = money.Amount, CurrencyCode = money.CurrencyCode });
            await db.SaveChangesAsync(cancellationToken);
        }

        return Result<Money, CatalogError>.Success(money);
    }

    public Task<Result<Money, CatalogError>> GetAsync(Guid id, CancellationToken cancellationToken = default) => throw new NotSupportedException();

    public Task<Money?> FindAsync(string name, int? limit, CancellationToken cancellationToken = default) => throw new NotSupportedException();

    public Task<Result<IReadOnlyList<string>, Kind>> NamesAsync(CancellationToken cancellationToken = default) => throw new NotSupportedException();

    public Task<long> CountAsync(IReadOnlyList<string> tags, CancellationToken cancellationToken = default) => throw new NotSupportedException();

    public IAsyncEnumerable<Money> WatchAsync(string name, CancellationToken cancellationToken = default) => throw new NotSupportedException();

    public Task<Result<IAsyncEnumerable<Money>, CatalogError>> FollowAsync(string name, CancellationToken cancellationToken = default) => throw new NotSupportedException();

    public Task<long> UploadAsync(IAsyncEnumerable<Money> items, CancellationToken cancellationToken = default) => throw new NotSupportedException();

    public Task<Empty> PingAsync(CancellationToken cancellationToken = default) => Task.FromResult(new Empty());
}

/// <summary>The callee's services: the change log, its DbContext on one shared in-memory SQLite connection.</summary>
internal static class HopCalleeServices
{
    public static IServiceCollection AddHopCallee(this IServiceCollection services, SqliteConnection db) => services
        .AddChangeLog()
        .AddDbContext<HopDbContext>((sp, o) => o.UseSqlite(db).AddInterceptors(sp.GetRequiredService<ChangeLogInterceptor>()));

    public static SqliteConnection OpenDatabase()
    {
        var db = new SqliteConnection("Data Source=:memory:");
        db.Open();
        using var ctx = new HopDbContext(new DbContextOptionsBuilder<HopDbContext>().UseSqlite(db).Options);
        ctx.Database.EnsureCreated();
        return db;
    }

    /// <summary>Every change set the callee wrote: actor, correlation ID and the tables of its changes.</summary>
    public static List<(string Actor, string CorrelationId, string Tables)> ChangeSets(SqliteConnection db)
    {
        using var ctx = new HopDbContext(new DbContextOptionsBuilder<HopDbContext>().UseSqlite(db).Options);
        var changes = ctx.Set<Change>().ToList();
        return ctx.Set<ChangeSet>().ToList()
            .Select(s => (s.Actor, s.CorrelationId, string.Join(",", changes.Where(c => c.ChangeSetId == s.Id).Select(c => $"{c.Operation} {c.TableName}"))))
            .ToList();
    }
}

public sealed class ChangeLogHopTests(Xunit.Abstractions.ITestOutputHelper log)
{
    private const string Actor = "orders-clerk@example";
    private const string Correlation = "corr-order-42";

    /// <summary>Done when: a change made in the callee from a caller's request carries the caller's actor and
    /// correlation ID in the callee's change log, in-process and remotely (decision 4).</summary>
    [Theory]
    [InlineData("local")]
    [InlineData("remote")]
    public async Task The_callees_change_log_records_the_callers_actor_and_correlation_id(string binding)
    {
        using var db = HopCalleeServices.OpenDatabase();
        await using var server = binding == "remote" ? await HopServer.StartAsync(db) : null;

        // The caller: an Orders-like host, with only the contract, the change log and the binding table.
        var bindings = server is null
            ? new RpcBindings().Local(CatalogRegistration.ServiceName)
            : new RpcBindings().Remote(CatalogRegistration.ServiceName, server.Address);
        var services = new ServiceCollection().AddChangeLog();
        if (server is null)
        {
            // Monolith mode: the callee is registered in the same host.
            services.AddHopCallee(db).AddCatalogImplementation<HopCallee>();
        }

        await using var sp = services.AddCatalog(bindings).BuildServiceProvider(new ServiceProviderOptions { ValidateScopes = true });
        await using (var request = sp.CreateAsyncScope())
        {
            request.ServiceProvider.GetRequiredService<ActorContext>().Set(Actor, Correlation);
            var catalog = request.ServiceProvider.GetRequiredService<ICatalog>();
            Assert.IsType(server is null ? typeof(CatalogLocal) : typeof(CatalogClient), catalog);

            var key = new IdempotencyKey(Guid.CreateVersion7());
            var r = await catalog.PutAsync(key, new Money(19.99m, "EUR"));
            Assert.Equal(new Money(19.99m, "EUR"), r.Value);

            // Rule 4: the same command again changes nothing, so no second change set.
            await catalog.PutAsync(key, new Money(19.99m, "EUR"));
        }

        var sets = HopCalleeServices.ChangeSets(db);
        log.WriteLine($"{binding}: the caller's scope has actor {Actor}, correlation ID {Correlation}; put sent twice with one key");
        foreach (var (actor, correlation, tables) in sets)
        {
            log.WriteLine($"{binding}: callee change set: actor {actor}, correlation ID {correlation}, changes [{tables}]");
        }

        Assert.Equal([(Actor, Correlation, "I hop_price")], sets);
    }
}

/// <summary>The callee as its own process would host it: Kestrel on a loopback HTTP/2 port, a DI scope per call.</summary>
internal sealed class HopServer : IAsyncDisposable
{
    private readonly WebApplication _app;

    private HopServer(WebApplication app, Uri address)
    {
        _app = app;
        Address = address;
    }

    public Uri Address { get; }

    public static async Task<HopServer> StartAsync(SqliteConnection db)
    {
        int port;
        using (var l = new TcpListener(IPAddress.Loopback, 0))
        {
            l.Start();
            port = ((IPEndPoint)l.LocalEndpoint).Port;
        }

        var builder = WebApplication.CreateSlimBuilder();
        builder.Logging.ClearProviders();
        builder.WebHost.ConfigureKestrel(k => k.Listen(IPAddress.Loopback, port, o => o.Protocols = HttpProtocols.Http2));
        builder.Services.AddHopCallee(db).AddScoped<ICatalog, HopCallee>();
        var app = builder.Build();
        app.MapCatalog(new RpcServerOptions());
        await app.StartAsync();
        return new HopServer(app, new Uri($"http://127.0.0.1:{port}"));
    }

    public async ValueTask DisposeAsync() => await _app.DisposeAsync();
}
