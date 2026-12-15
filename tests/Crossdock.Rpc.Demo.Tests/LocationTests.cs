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
    /// The demo's checks through the binding table (<c>demos/Crossdock.Rpc.Demo/Location.cs</c>): the caller only
    /// knows <c>IItemCatalog</c>. The in-process adapter runs in strict mode, as in every test host (decision 21): a
    /// decimal keeps its scale in a direct call (<c>1</c>) but reads back from the wire at the codec's scale
    /// (<c>1.000000</c>), equal as a value but not as text; strict mode round-trips through cxw, so the paths match.
    /// </summary>
    internal static async Task<string> ChecksThrough(RpcBindings bindings, Type expected)
    {
        var (ok, type, output) = await Location.ChecksThroughAsync(bindings);
        Assert.True(ok, output);
        Assert.Equal(expected.Name, type);
        return output;
    }

    internal static RpcBindings Strict() => Location.StrictBindings();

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
                // On a loaded machine the 5 ms can run out before the check: then the call is refused as already
                // expired, which is still a refusal before sending. The budget path itself is checked without timing
                // in A_call_with_less_than_the_minimum_budget_left_is_not_sent.
                Assert.True(
                    e.Detail!.EndsWith("less than the minimum budget of 10 ms; the call was not sent", StringComparison.Ordinal)
                    || e.Detail == "the deadline passed before the call started",
                    e.Detail);
            }

            Assert.False(listener.Pending(), $"{name}: the client opened a connection");
        }

        Assert.Equal(0, counting.Calls);
    }

    [Fact]
    [System.Diagnostics.CodeAnalysis.SuppressMessage("Crossdock.Rpc", "CXRPC001", Justification = "Runs the same refused call once per path (remote and in-process), to compare the paths.")]
    public async Task A_call_with_less_than_the_minimum_budget_left_is_not_sent()
    {
        // The same rule at a scale no scheduler delay reaches: 5 s left against a minimum of 10 s.
        using var listener = new TcpListener(IPAddress.Loopback, 0);
        listener.Start();
        var address = new Uri($"http://127.0.0.1:{((IPEndPoint)listener.LocalEndpoint).Port}");
        var counting = new CountingCatalog();
        var paths = new IItemCatalog[]
        {
            new ItemCatalogClient(new RpcChannel(address, new RpcChannelOptions { MinBudget = TimeSpan.FromSeconds(10) })),
            new ItemCatalogLocal(counting, new RpcLocalOptions { MinBudget = TimeSpan.FromSeconds(10) }),
        };
        foreach (var catalog in paths)
        {
            using (RpcScope.Begin(TimeSpan.FromSeconds(5)))
            {
                var e = await Assert.ThrowsAsync<RpcException>(() => catalog.GetBySkuAsync(DemoCatalog.Sku));
                Assert.Equal(RpcStatus.DeadlineExceeded, e.Status);
                Assert.EndsWith("less than the minimum budget of 10000 ms; the call was not sent", e.Detail, StringComparison.Ordinal);
            }

            Assert.False(listener.Pending());
        }

        Assert.Equal(0, counting.Calls);
    }

    [Fact]
    public async Task The_demos_refusal_scene_passes()
    {
        var output = new StringWriter();
        Assert.True(await Location.RunAsync(2, output), output.ToString());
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
    private static string? Library { get; } = Location.NativeLibrary();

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

    [Fact]
    public async Task The_demos_first_scene_passes_with_all_three_bindings()
    {
        if (Library is null)
        {
            Assert.False(RustDemo.Required, "arch-rpc-demo-native is not built: run `cargo build -p arch-rpc-demo-native` in arch/");
            return;
        }

        var output = new StringWriter();
        Assert.True(await Location.RunAsync(1, output), output.ToString());
    }
}
