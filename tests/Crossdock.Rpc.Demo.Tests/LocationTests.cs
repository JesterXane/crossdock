using System.Net;
using System.Net.Sockets;
using Crossdock.Kernel;
using Crossdock.Pim.Contracts;
using Crossdock.Pim.Contracts.Wire;
using Crossdock.Rpc.Native;
using Crossdock.Rpc.Tests;
using Microsoft.Extensions.DependencyInjection;

namespace Crossdock.Rpc.Demo.Tests;

/// <summary>
/// ARCH 8's Done when, on PIM's real <c>IItemCatalog</c> (JAM-675): the same test through every binding, with
/// identical results; and a call with 5 ms left refused before it is sent (decisions 6 and 20). The change-log hop is
/// <c>tests/Crossdock.Rpc.Tests/ChangeLogHop.cs</c>; the loop over <c>GetBySkuAsync</c> is CXRPC001
/// (<c>tests/Crossdock.Rpc.Analyzers.Tests</c>).
/// </summary>
public sealed class LocationTests
{
    /// <summary>
    /// The demo's checks through the binding table: the caller only knows <c>IItemCatalog</c>. The in-process adapter
    /// runs in strict mode, as in every test host (decision 21): a decimal keeps its scale in a direct call (<c>1</c>)
    /// but reads back from the wire at the codec's scale (<c>1.000000</c>), equal as a value but not as text, and strict
    /// mode round-trips each request and reply through cxw so the two paths match exactly.
    /// </summary>
    internal static async Task<string> ChecksThrough(RpcBindings bindings, Type expected)
    {
        var services = new ServiceCollection().AddItemCatalogImplementation<DemoCatalog>().AddItemCatalog(bindings);
        await using var sp = services.BuildServiceProvider(new ServiceProviderOptions { ValidateScopes = true });
        await using var scope = sp.CreateAsyncScope();
        var catalog = scope.ServiceProvider.GetRequiredService<IItemCatalog>();
        Assert.IsType(expected, catalog);
        var output = new StringWriter();
        Assert.True(await Checks.RunAsync(catalog, output), output.ToString());
        return output.ToString();
    }

    internal static RpcBindings Strict() => new() { LocalOptions = new RpcLocalOptions { StrictMode = true } };

    [Fact]
    public async Task The_same_test_gives_identical_results_in_process_and_remotely()
    {
        await using var server = await DemoServer.StartAsync(0);
        var local = await ChecksThrough(Strict().Local(ItemCatalogRegistration.ServiceName), typeof(ItemCatalogLocal));
        var remote = await ChecksThrough(new RpcBindings().Remote(ItemCatalogRegistration.ServiceName, server.Binary), typeof(ItemCatalogClient));
        Assert.Equal(local, remote);
        Assert.Equal(10, local.Split('\n').Count(l => l.StartsWith("ok  ", StringComparison.Ordinal)));
    }

    [Fact]
    [System.Diagnostics.CodeAnalysis.SuppressMessage("Crossdock.Rpc", "CXRPC001", Justification = "Runs the same refused call once per path (remote and in-process), to compare the paths.")]
    public async Task A_call_with_5_ms_left_is_not_sent()
    {
        // A loopback listener that counts the connections the client opens: a sent call would open one.
        using var listener = new TcpListener(IPAddress.Loopback, 0);
        listener.Start();
        var address = new Uri($"http://127.0.0.1:{((IPEndPoint)listener.LocalEndpoint).Port}");
        var budget = new RpcChannelOptions { MinBudget = TimeSpan.FromMilliseconds(10) };
        var counting = new CountingCatalog();
        var paths = new (string Name, IItemCatalog Catalog)[]
        {
            ("remote", new ItemCatalogClient(new RpcChannel(address, budget))),
            ("local", new ItemCatalogLocal(counting, new RpcLocalOptions { MinBudget = TimeSpan.FromMilliseconds(10) })),
        };
        foreach (var (name, catalog) in paths)
        {
            using (RpcScope.Begin(TimeSpan.FromMilliseconds(5)))
            {
                var e = await Assert.ThrowsAsync<RpcException>(() => catalog.GetBySkuAsync(DemoCatalog.Sku));
                Assert.Equal(RpcStatus.DeadlineExceeded, e.Status);
                Assert.EndsWith("less than the minimum budget of 10 ms; the call was not sent", e.Detail, StringComparison.Ordinal);
            }

            Assert.False(listener.Pending(), $"{name}: the client opened a connection");
        }

        Assert.Equal(0, counting.Calls);
    }

    /// <summary>The demo catalog, counting the calls that reach it.</summary>
    private sealed class CountingCatalog : IItemCatalog
    {
        private readonly DemoCatalog _inner = new();

        public int Calls { get; private set; }

        public Task<Result<Item, Error<CatalogErrorCode>>> GetByIdAsync(ItemId id, CancellationToken cancellationToken = default)
        {
            Calls++;
            return _inner.GetByIdAsync(id, cancellationToken);
        }

        public Task<Result<Item, Error<CatalogErrorCode>>> GetBySkuAsync(string sku, CancellationToken cancellationToken = default)
        {
            Calls++;
            return _inner.GetBySkuAsync(sku, cancellationToken);
        }

        public Task<Result<ItemBatch, Error<CatalogErrorCode>>> GetManyBySkuAsync(IReadOnlyList<string> skus, CancellationToken cancellationToken = default)
        {
            Calls++;
            return _inner.GetManyBySkuAsync(skus, cancellationToken);
        }

        public Task<Result<Page<Item>, Error<CatalogErrorCode>>> ListItemsAsync(string? cursor, int limit, CancellationToken cancellationToken = default)
        {
            Calls++;
            return _inner.ListItemsAsync(cursor, limit, cancellationToken);
        }

        public Task<Result<ConversionResult, Error<ConversionErrorCode>>> ConvertAsync(ItemId itemId, decimal quantity, string from, string to, CancellationToken cancellationToken = default)
        {
            Calls++;
            return _inner.ConvertAsync(itemId, quantity, from, to, cancellationToken);
        }

        public Task<Result<ConversionResult, Error<ConversionErrorCode>>> ConvertBySkuAsync(string sku, decimal quantity, string from, string to, CancellationToken cancellationToken = default)
        {
            Calls++;
            return _inner.ConvertBySkuAsync(sku, quantity, from, to, cancellationToken);
        }
    }
}

/// <summary>
/// The same test through the native binding: PIM's <c>ItemCatalog</c> served by the Rust demo's item, loaded from
/// <c>arch-rpc-demo-native</c>'s library (decision 1). It needs the library, so it carries <c>Toolchain=Rust</c>.
/// </summary>
[Trait("Toolchain", "Rust")]
public sealed class NativeLocationTests
{
    private static string? Library { get; } = Find();

    private static string? Find()
    {
        if (Environment.GetEnvironmentVariable("CROSSDOCK_ARCH_RPC_DEMO_NATIVE") is { Length: > 0 } p)
        {
            return File.Exists(p) ? p : null;
        }

        var file = OperatingSystem.IsWindows() ? "arch_rpc_demo_native.dll" : OperatingSystem.IsMacOS() ? "libarch_rpc_demo_native.dylib" : "libarch_rpc_demo_native.so";
        for (var d = new DirectoryInfo(AppContext.BaseDirectory); d is not null; d = d.Parent)
        {
            if (File.Exists(Path.Combine(d.FullName, "Crossdock.slnx")))
            {
                var lib = Path.Combine(d.FullName, "arch", "target", "debug", file);
                return File.Exists(lib) ? lib : null;
            }
        }

        return null;
    }

    [Fact]
    public async Task The_same_test_gives_identical_results_through_the_native_library()
    {
        if (Library is null)
        {
            Assert.False(RustDemo.Required, "arch-rpc-demo-native is not built: run `cargo build -p arch-rpc-demo-native` in arch/");
            return;
        }

        var local = await LocationTests.ChecksThrough(LocationTests.Strict().Local(ItemCatalogRegistration.ServiceName), typeof(ItemCatalogLocal));
        var native = await LocationTests.ChecksThrough(
            new RpcBindings().UseNativeRpc().Native(ItemCatalogRegistration.ServiceName, Library),
            typeof(ItemCatalogClient));
        Assert.Equal(local, native);
    }
}
