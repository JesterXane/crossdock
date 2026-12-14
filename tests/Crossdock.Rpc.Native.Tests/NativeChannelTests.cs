using Crossdock.Kernel;
using Crossdock.Rpc.Native;
using Crossdock.Sample.Contracts;
using Crossdock.Sample.Contracts.Wire;
using Microsoft.Extensions.DependencyInjection;

using Crossdock.Rpc.Tests;

namespace Crossdock.Rpc.Native.Tests;

/// <summary>
/// The native libraries this class loads (ARCH 8, wiki ARCH-RPC-FFI-Format), built in <c>arch/</c> with
/// <c>cargo build -p arch-rpc-demo-sample-native -p arch-rpc-demo-native</c>, or the paths in
/// <c>CROSSDOCK_ARCH_RPC_DEMO_SAMPLE_NATIVE</c> and <c>CROSSDOCK_ARCH_RPC_DEMO_NATIVE</c>.
/// </summary>
public static class NativeLibraries
{
    /// <summary>The golden sample <c>Catalog</c> 1.0 server, or null when it is not built.</summary>
    public static string? Sample { get; } = Find("CROSSDOCK_ARCH_RPC_DEMO_SAMPLE_NATIVE", "arch_rpc_demo_sample_native");

    /// <summary>PIM's <c>ItemCatalog</c>, from the ARCH 7 demo's in-memory item, or null when it is not built.</summary>
    public static string? Pim { get; } = Find("CROSSDOCK_ARCH_RPC_DEMO_NATIVE", "arch_rpc_demo_native");

    private static string? Find(string variable, string crate)
    {
        if (Environment.GetEnvironmentVariable(variable) is { Length: > 0 } p)
        {
            return File.Exists(p) ? p : null;
        }

        var file = OperatingSystem.IsWindows() ? $"{crate}.dll"
            : OperatingSystem.IsMacOS() ? $"lib{crate}.dylib"
            : $"lib{crate}.so";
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
}

/// <summary>A test that needs the native libraries: skipped until they are built, failed in CI when they are not.</summary>
public sealed class NativeFactAttribute : FactAttribute
{
    public NativeFactAttribute()
    {
        if ((NativeLibraries.Sample is null || NativeLibraries.Pim is null) && !RustDemo.Required)
        {
            Skip = "the native libraries are not built: run `cargo build -p arch-rpc-demo-sample-native -p arch-rpc-demo-native` in arch/";
        }
    }
}

/// <summary>
/// The generated C# client over <see cref="NativeRpcChannel"/> (ARCH 8): a Rust service loaded into this process,
/// called through <c>rpc-ffi/1</c>, gives the same results as the same Rust service over HTTP/2
/// (<see cref="CrossLanguageTests"/>). They need Rust builds, so they carry the trait <c>Toolchain=Rust</c>.
/// </summary>
[Trait("Toolchain", "Rust")]
public sealed class NativeChannelTests
{
    private static string SampleLibrary => NativeLibraries.Sample
        ?? throw new InvalidOperationException("arch-rpc-demo-sample-native is not built");

    private static string PimLibrary => NativeLibraries.Pim
        ?? throw new InvalidOperationException("arch-rpc-demo-native is not built");

    [NativeFact]
    public async Task Every_method_form_through_the_native_library()
    {
        using var ch = new NativeRpcChannel(SampleLibrary);
        var client = new CatalogClient(ch);

        Assert.Equal(new Money(12.5m, "EUR"), (await client.GetAsync(Guid.Parse(Shop.Item))).Value);
        Assert.Equal(new CatalogError("no such item"), (await client.GetAsync(Guid.Parse(Shop.Missing))).Error);
        Assert.Equal(Kind.Labor, (await client.NamesAsync()).Error);
        Assert.Equal(new Money(7, "USD"), await client.FindAsync("x", 7));
        Assert.Null(await client.FindAsync("none", null));
        Assert.Equal(2, await client.CountAsync(["a", "b"]));
        Assert.Equal(new Empty(), await client.PingAsync());
        var key = Guid.Parse(Shop.Item);
        Assert.Equal(new Money(3, "GBP"), (await client.PutAsync(new IdempotencyKey(key), new Money(3, "GBP"))).Value);

        var f = await Assert.ThrowsAsync<RpcException>(() => client.FindAsync("fail", null));
        Assert.Equal((RpcStatus.NotFound, "no 100% match: é"), (f.Status, f.Detail));
        f = await Assert.ThrowsAsync<RpcException>(() => client.FindAsync("panic", null));
        Assert.Equal((RpcStatus.Internal, "the handler panicked"), (f.Status, f.Detail));

        Assert.Equal(
            [new Money(1, "EUR"), new Money(2, "EUR"), new Money(3, "EUR")],
            await client.WatchAsync("EUR").ToListAsync());
        Assert.Equal([new Money(1, "CHF"), new Money(2, "CHF")], await (await client.FollowAsync("CHF")).Value.ToListAsync());
        Assert.Equal(new CatalogError("no such list"), (await client.FollowAsync("missing")).Error);
        var got = new List<Money>();
        f = await Assert.ThrowsAsync<RpcException>(async () =>
        {
            await foreach (var m in (await client.FollowAsync("broken")).Value)
            {
                got.Add(m);
            }
        });
        Assert.Equal((2, RpcStatus.Unavailable, "the list went away"), (got.Count, f.Status, f.Detail));
        Assert.Equal(5, await client.UploadAsync(Items.Of(Enumerable.Range(0, 5).Select(i => new Money(i, "EUR")))));
    }

    [NativeFact]
    public async Task Deadlines_cancellation_and_the_minimum_budget()
    {
        using var ch = new NativeRpcChannel(SampleLibrary, new NativeRpcChannelOptions { MinBudget = TimeSpan.FromMilliseconds(50) });
        var client = new CatalogClient(ch);

        // The scope's deadline reaches the Rust host, which ends the call.
        using (RpcScope.Begin(TimeSpan.FromMilliseconds(200)))
        {
            var f = await Assert.ThrowsAsync<RpcException>(() => client.FindAsync("slow", null));
            Assert.Equal((RpcStatus.DeadlineExceeded, "the deadline passed before the handler finished"), (f.Status, f.Detail));
        }

        // Less time left than the minimum budget: refused before it crosses the ABI.
        using (RpcScope.Begin(TimeSpan.FromMilliseconds(10)))
        {
            var f = await Assert.ThrowsAsync<RpcException>(() => client.PingAsync());
            Assert.Equal(RpcStatus.DeadlineExceeded, f.Status);
            Assert.Contains("less than the minimum budget of 50 ms", f.Detail, StringComparison.Ordinal);
        }

        // A cancelled token cancels the call in the service; the channel still serves calls.
        using var cts = new CancellationTokenSource(TimeSpan.FromMilliseconds(100));
        await Assert.ThrowsAnyAsync<OperationCanceledException>(() => client.FindAsync("slow", null, cts.Token));
        Assert.Equal(new Empty(), await client.PingAsync());
    }

    [NativeFact]
    public void The_channel_lists_the_librarys_methods()
    {
        using var ch = new NativeRpcChannel(SampleLibrary);
        Assert.Equal(9, ch.Methods.Count);
        Assert.Contains(new RpcMethod("put", "/sample.Catalog/put", RpcMethodKind.Unary, true), ch.Methods);
        Assert.Contains(new RpcMethod("upload", "/sample.Catalog/upload", RpcMethodKind.ClientStreaming, false), ch.Methods);
        Assert.True(ch.Serves("sample.Catalog"));
        Assert.False(ch.Serves("pim.ItemCatalog"));
    }

    [NativeFact]
    public async Task Two_service_libraries_load_side_by_side()
    {
        // Decision 33: each library has its own function-pointer table, so both are served in one process.
        using var sample = new NativeRpcChannel(SampleLibrary);
        using var pim = new NativeRpcChannel(PimLibrary);
        Assert.True(pim.Serves("pim.ItemCatalog"));
        Assert.False(pim.Serves("sample.Catalog"));
        Assert.Equal(new Empty(), await new CatalogClient(sample).PingAsync());
        Assert.Contains(pim.Methods, m => m.Path == "/pim.ItemCatalog/get_by_sku");
    }

    [NativeFact]
    public async Task A_native_binding_resolves_the_generated_client()
    {
        var bindings = new RpcBindings().UseNativeRpc().Native(CatalogRegistration.ServiceName, SampleLibrary);
        await using (var sp = new ServiceCollection().AddCatalog(bindings).BuildServiceProvider())
        {
            await using var scope = sp.CreateAsyncScope();
            var c = scope.ServiceProvider.GetRequiredService<ICatalog>();
            Assert.IsType<CatalogClient>(c);
            Assert.Equal(2, await c.CountAsync(["a", "b"]));
        }

        // A library that serves another service is refused when the channel is made.
        var wrong = new RpcBindings().UseNativeRpc().Native(CatalogRegistration.ServiceName, PimLibrary);
        await using var sp2 = new ServiceCollection().AddCatalog(wrong).BuildServiceProvider();
        await using var scope2 = sp2.CreateAsyncScope();
        var e = Assert.Throws<RpcBindingException>(() => scope2.ServiceProvider.GetRequiredService<ICatalog>());
        Assert.Equal($"the native library {PimLibrary} serves no method of `sample.Catalog`", e.Message);
    }

    [NativeFact]
    public void Disposing_the_channel_ends_its_open_calls()
    {
        var ch = new NativeRpcChannel(SampleLibrary);
        var call = ch.StartAsync(new CallStart("/sample.Catalog/upload"), CancellationToken.None).AsTask().Result;
        ch.Dispose();
        var f = Assert.ThrowsAny<Exception>(() => call.ReceiveAsync(CancellationToken.None).AsTask().GetAwaiter().GetResult());
        Assert.True(f is RpcException or ObjectDisposedException, f.ToString());
        Assert.Throws<ObjectDisposedException>(() => ch.StartAsync(new CallStart("/sample.Catalog/ping"), CancellationToken.None));
    }
}
