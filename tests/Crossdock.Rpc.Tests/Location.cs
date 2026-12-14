using Crossdock.Kernel;
using Crossdock.Sample.Contracts;
using Crossdock.Sample.Contracts.Wire;
using Microsoft.Extensions.DependencyInjection;

namespace Crossdock.Rpc.Tests;

/// <summary>
/// The revision 1.1 metadata golden files (<c>meta-*.headers</c> and <c>.context</c>, ARCH 8): the C# reader and
/// writer give what the Rust ones gave.
/// </summary>
public sealed class MetadataGoldenTests
{
    private static string ContextText(RpcMetadata m)
    {
        var o = new System.Text.StringBuilder();
        void Line(string n, string v) => o.Append(n).Append(": ").Append(v).Append('\n');
        if (m.TraceParent is { } t)
        {
            Line("traceparent", t.Text);
        }

        if (m.Identity is { } id)
        {
            Line("crossdock-identity", Convert.ToHexStringLower(id));
        }

        if (m.Baggage is { } b)
        {
            Line("baggage", b);
        }

        foreach (var (n, v) in new[]
        {
            ("crossdock-actor", m.Actor), ("crossdock-correlation-id", m.CorrelationId),
            ("crossdock-tenant", m.Tenant), ("crossdock-cell", m.Cell),
        })
        {
            if (v is not null)
            {
                Line(n, v);
            }
        }

        if (m.IdempotencyKey is { } k)
        {
            Line("idempotency-key", k.ToString("D"));
        }

        if (m.Priority.Text is { } p)
        {
            Line("priority", p);
        }

        return o.ToString();
    }

    [Fact]
    public void Every_metadata_case_reads_to_its_context_and_writes_back()
    {
        var stems = Repo.Stems("headers").Where(s => s.StartsWith("meta-", StringComparison.Ordinal)).ToList();
        Assert.True(stems.Count >= 30, $"{stems.Count} meta cases");
        foreach (var stem in stems)
        {
            var headers = File.ReadAllText(Path.Combine(Repo.GoldenDir, stem + ".headers")).Replace("\r\n", "\n");
            var fields = headers.Split('\n', StringSplitOptions.RemoveEmptyEntries)
                .Select(l => l.Split(": ", 2))
                .ToDictionary(p => p[0], p => p[1]);
            var m = RpcMetadata.Read(n => fields.TryGetValue(n, out var v) ? v : null);
            var context = File.ReadAllText(Path.Combine(Repo.GoldenDir, stem + ".context")).Replace("\r\n", "\n");
            Assert.True(context == ContextText(m), $"{stem}: read\n{ContextText(m)}");
            var written = string.Concat(m.HeaderFields(m.IdempotencyKey).Select(f => $"{f.Name}: {f.Value}\n"));
            if (stem.StartsWith("meta-drop-", StringComparison.Ordinal))
            {
                Assert.True(context.Length == 0, $"{stem}: a dropped case keeps nothing");
                Assert.True(written.Length == 0, $"{stem}: wrote\n{written}");
            }
            else
            {
                Assert.True(written == headers, $"{stem}: wrote\n{written}");
            }
        }
    }
}

/// <summary>A test actor link over a scoped holder, recording what it applies (decision 31).</summary>
internal sealed class Who
{
    public RpcActor Actor { get; set; }
}

internal sealed class TestLink : IRpcActorLink
{
    public RpcActor Read(IServiceProvider services) => services.GetService<Who>()?.Actor ?? default;

    public void Apply(IServiceProvider services, RpcActor actor)
    {
        if (services.GetService<Who>() is { } w)
        {
            w.Actor = actor;
        }

        if (services.GetService<Seen>() is { } seen)
        {
            lock (seen.Applied)
            {
                seen.Applied.Add(actor);
            }
        }
    }
}

/// <summary>
/// Location transparency (ARCH 8): the in-process adapter gives what the wire gives, runs the remote call's checks,
/// and the binding table picks the path. The C# side of Rust's <c>testing/arch-wire-compile/tests/local.rs</c>.
/// </summary>
public sealed class LocationTests
{
    private static readonly RpcLocalOptions Plain = new();
    private static readonly RpcLocalOptions Strict = new() { StrictMode = true };

    private static async Task<List<T>> All<T>(IAsyncEnumerable<T> items)
    {
        var l = new List<T>();
        await foreach (var i in items)
        {
            l.Add(i);
        }

        return l;
    }

    private static async IAsyncEnumerable<Money> Three()
    {
        for (var i = 1; i <= 3; i++)
        {
            await Task.Yield();
            yield return new Money(i, "EUR");
        }
    }

    /// <summary>Every method's result, as one text, so two paths can be compared.</summary>
    private static async Task<string> Results(ICatalog c)
    {
        var o = new List<string>
        {
            (await c.GetAsync(Guid.Parse(Shop.Item))).ToString()!,
            (await c.GetAsync(Guid.Parse(Shop.Missing))).ToString()!,
            (await c.NamesAsync()).ToString()!,
            $"{await c.FindAsync("x", 7)}",
            $"{await c.FindAsync("none", null)}",
            $"{await c.CountAsync(["a", "b"])}",
            (await c.PutAsync(new IdempotencyKey(Guid.CreateVersion7()), new Money(3, "USD"))).ToString()!,
            string.Join(",", await All(c.WatchAsync("w"))),
            string.Join(",", await All((await c.FollowAsync("f")).Value)),
            (await c.FollowAsync("missing")).Error.ToString(),
            $"{await c.UploadAsync(Three())}",
            $"{await c.PingAsync()}",
        };
        var fail = await Assert.ThrowsAsync<RpcException>(() => c.FindAsync("fail", null));
        o.Add($"{fail.Status} {fail.Detail}");
        var broken = await Assert.ThrowsAsync<RpcException>(async () => await All((await c.FollowAsync("broken")).Value));
        o.Add($"{broken.Status} {broken.Detail}");
        return string.Join("\n", o);
    }

    /// <summary>Decimals without their trailing zeros.</summary>
    private static string Scale(string s) =>
        System.Text.RegularExpressions.Regex.Replace(
            System.Text.RegularExpressions.Regex.Replace(s, @"\.(\d*?)0+(?=\D|$)", ".$1"), @"\.(?=\D|$)", string.Empty);

    [Fact]
    public async Task The_adapter_gives_what_the_wire_gives_strict_or_not()
    {
        await using var server = await CatalogServer.StartAsync();
        using var ch = server.Channel();
        var remote = await Results(new CatalogClient(ch));
        Assert.Equal(remote, await Results(new CatalogLocal(new Shop(new Seen()), Strict)));

        // Without strict mode no value is written as cxw, so a decimal keeps its scale (12.5, not the wire's 12.5000).
        Assert.Equal(Scale(remote), Scale(await Results(new CatalogLocal(new Shop(new Seen()), Plain))));
    }

    [Fact]
    public async Task Strict_mode_refuses_what_the_wire_refuses()
    {
        await using var server = await CatalogServer.StartAsync();
        using var ch = server.Channel();
        var bad = "\uD800";
        var remote = await Assert.ThrowsAsync<RpcException>(() => new CatalogClient(ch).FindAsync(bad, null));
        var local = await Assert.ThrowsAsync<RpcException>(() => new CatalogLocal(new Shop(new Seen()), Strict).FindAsync(bad, null));
        Assert.Equal(remote.Status, local.Status);
        Assert.Equal(remote.Detail, local.Detail);
        Assert.Equal(RpcStatus.InvalidArgument, local.Status);
    }

    [Fact]
    public async Task The_callee_runs_in_the_callers_context()
    {
        var seen = new Seen();
        var local = new CatalogLocal(new Shop(seen), Plain);
        var m = new RpcMetadata { Actor = "ops", CorrelationId = "c-1", Tenant = "t", Cell = "eu", Baggage = "k=v" };
        using (RpcScope.Begin(TimeSpan.FromMinutes(1), m))
        {
            await local.PingAsync();
            Assert.Equal(new Money(0, "USD"), await local.FindAsync("x", null));
        }

        Assert.True(seen.Deadline);
        Assert.Equal(m.AsSent(null), seen.Metadata);
        var key = Guid.CreateVersion7();
        await local.PutAsync(new IdempotencyKey(key), new Money(1, "EUR"));
        Assert.Equal((key, key), (seen.Keys.Single().Metadata!.Value, seen.Keys.Single().Parameter));
    }

    [Fact]
    [System.Diagnostics.CodeAnalysis.SuppressMessage("Crossdock.Rpc", "CXRPC001", Justification = "Runs the same call once per path (in-process and remote), to compare the paths.")]
    public async Task The_minimum_budget_and_cancellation_apply_on_both_paths()
    {
        await using var server = await CatalogServer.StartAsync();
        using var ch = new RpcChannel(server.H2, new RpcChannelOptions { MinBudget = TimeSpan.FromSeconds(5) });
        ICatalog[] paths = [new CatalogClient(ch), new CatalogLocal(new Shop(new Seen()), new RpcLocalOptions { MinBudget = TimeSpan.FromSeconds(5) })];
        foreach (var c in paths)
        {
            using (RpcScope.Begin(TimeSpan.FromSeconds(1)))
            {
                var e = await Assert.ThrowsAsync<RpcException>(() => c.PingAsync());
                Assert.Equal(RpcStatus.DeadlineExceeded, e.Status);
                Assert.EndsWith("less than the minimum budget of 5000 ms; the call was not sent", e.Detail, StringComparison.Ordinal);
            }

            using var cts = new CancellationTokenSource();
            await cts.CancelAsync();
            await Assert.ThrowsAnyAsync<OperationCanceledException>(() => c.PingAsync(cts.Token));
        }

        Assert.Null(server.Seen.Metadata);
    }

    [Fact]
    public async Task A_deadline_that_passes_in_process_is_deadline_exceeded()
    {
        var seen = new Seen();
        var local = new CatalogLocal(new Shop(seen), Plain);
        using (RpcScope.Begin(TimeSpan.FromMilliseconds(50)))
        {
            var e = await Assert.ThrowsAsync<RpcException>(() => local.FindAsync("slow", null));
            Assert.Equal(RpcStatus.DeadlineExceeded, e.Status);
        }

        Assert.Equal(1, seen.Cancelled);
    }

    [Fact]
    [System.Diagnostics.CodeAnalysis.SuppressMessage("Crossdock.Rpc", "CXRPC001", Justification = "Makes chatty calls on purpose, to test that strict mode refuses them on each path.")]
    public async Task Strict_mode_refuses_a_chatty_call_on_both_paths()
    {
        await using var server = await CatalogServer.StartAsync();
        using var ch = server.Channel();
        ICatalog[] paths = [new CatalogClient(ch), new CatalogLocal(new Shop(new Seen()), Plain)];
        foreach (var c in paths)
        {
            using (RpcScope.BeginStrict())
            {
                await c.PingAsync();
                var e = await Assert.ThrowsAsync<RpcException>(() => c.PingAsync());
                Assert.Equal(RpcStatus.FailedPrecondition, e.Status);
                Assert.Equal("chatty call: /sample.Catalog/ping called twice in one call context", e.Detail);
                await All(c.WatchAsync("w"));
                await Assert.ThrowsAsync<RpcException>(() => All(c.WatchAsync("w")));
            }

            // Outside a strict scope nothing is counted.
            await c.PingAsync();
            await c.PingAsync();
        }

        var counter = new RpcCallCounter();
        counter.Count("/p.S/many", batch: true);
        counter.Count("/p.S/many", batch: true);
    }

    [Fact]
    public async Task A_strict_handler_gets_a_fresh_count()
    {
        await using var server = await CatalogServer.StartAsync(strict: true);
        using var ch = server.Channel();
        await new CatalogClient(ch).PingAsync();
        Assert.True(server.Seen.Strict);

        var seen = new Seen();
        await new CatalogLocal(new Shop(seen), Strict).PingAsync();
        Assert.True(seen.Strict);
        await new CatalogLocal(new Shop(seen), Plain).PingAsync();
        Assert.False(seen.Strict);
    }

    [Fact]
    public void A_service_with_no_binding_is_a_startup_error()
    {
        var e = Assert.Throws<RpcBindingException>(() => new ServiceCollection().AddCatalog(new RpcBindings()));
        Assert.Equal("sample.Catalog", e.Service);
        Assert.Equal("no binding for service `sample.Catalog`: add it to the host's binding table as local, remote or native", e.Message);

        var native = Assert.Throws<RpcBindingException>(() =>
            new ServiceCollection().AddCatalog(new RpcBindings().Native(CatalogRegistration.ServiceName, "libcatalog.so")));
        Assert.Contains("no native transport is registered", native.Message, StringComparison.Ordinal);
    }

    [Fact]
    [System.Diagnostics.CodeAnalysis.SuppressMessage("Crossdock.Rpc", "CXRPC001", Justification = "Runs the same call once per binding table, to compare the bindings.")]
    public async Task The_binding_table_picks_the_path_and_the_actor_flows_both_ways()
    {
        await using var server = await CatalogServer.StartAsync(link: new TestLink());
        foreach (var bindings in new[]
        {
            new RpcBindings().Local(CatalogRegistration.ServiceName),
            new RpcBindings().Remote(CatalogRegistration.ServiceName, server.H2),
        })
        {
            var seen = new Seen();
            var services = new ServiceCollection()
                .AddSingleton(seen)
                .AddScoped<Who>()
                .AddSingleton<IRpcActorLink>(new TestLink())
                .AddCatalogImplementation<Shop>()
                .AddCatalog(bindings);
            await using var sp = services.BuildServiceProvider(new ServiceProviderOptions { ValidateScopes = true, ValidateOnBuild = true });
            await using var scope = sp.CreateAsyncScope();
            scope.ServiceProvider.GetRequiredService<Who>().Actor = new RpcActor("ops@example", "corr-1");
            var c = scope.ServiceProvider.GetRequiredService<ICatalog>();
            var local = bindings.Get(CatalogRegistration.ServiceName) is RpcBinding.Local;
            Assert.IsType(local ? typeof(CatalogLocal) : typeof(CatalogClient), c);
            await c.PingAsync();
            var got = local ? seen.Metadata! : server.Seen.Metadata!;
            Assert.Equal(("ops@example", "corr-1"), (got.Actor, got.CorrelationId));
            Assert.Equal(new RpcActor("ops@example", "corr-1"), (local ? seen : server.Seen).Applied.Last());

            // The scope's own metadata wins over the link.
            using (RpcScope.Begin(metadata: new RpcMetadata { Actor = "job" }))
            {
                await c.PingAsync();
            }

            got = local ? seen.Metadata! : server.Seen.Metadata!;
            Assert.Equal(("job", "corr-1"), (got.Actor, got.CorrelationId));
        }
    }
}
