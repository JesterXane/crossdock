using System.Diagnostics;
using System.Diagnostics.CodeAnalysis;
using System.Net;
using System.Net.Sockets;
using Crossdock.Pim.Contracts;
using Crossdock.Pim.Contracts.Wire;
using Crossdock.Rpc.Native;
using Microsoft.Extensions.DependencyInjection;

namespace Crossdock.Rpc.Demo;

/// <summary>
/// ARCH 8's visual demo (JAM-675, decision 12), run by <c>location --scene N</c>. Each scene returns whether every
/// outcome was the expected one.
/// <list type="number">
/// <item>The same checks on <c>IItemCatalog</c> in-process, over loopback and through the native library, from the
/// binding table alone: identical output.</item>
/// <item>A call with 5 ms left on its deadline, with a minimum budget of 10 ms: refused, and never sent.</item>
/// <item>A loop over <c>GetBySkuAsync</c>: the C# build fails with CXRPC001, and <c>arch-chatty</c> fails on the same
/// loop in Rust; the batch call passes both.</item>
/// </list>
/// The change-log hop (decision 4) uses the test-only golden contract, which compiles against the golden Kernel and so
/// can't share this project; the recording runs its test, <c>tests/Crossdock.Rpc.Tests/ChangeLogHop.cs</c>.
/// </summary>
public static class Location
{
    public const int Scenes = 3;

    public static async Task<bool> RunAsync(int scene, TextWriter output) => scene switch
    {
        1 => await SameTestAsync(output),
        2 => await RefusedAsync(output),
        3 => await ChattyAsync(output),
        _ => throw new ArgumentOutOfRangeException(nameof(scene), scene, $"scenes are 1 to {Scenes}"),
    };

    /// <summary>The repository root: the first folder above the program that holds <c>Crossdock.slnx</c>.</summary>
    public static string? RepositoryRoot()
    {
        for (var d = new DirectoryInfo(AppContext.BaseDirectory); d is not null; d = d.Parent)
        {
            if (File.Exists(Path.Combine(d.FullName, "Crossdock.slnx")))
            {
                return d.FullName;
            }
        }

        return null;
    }

    /// <summary>
    /// <c>arch-rpc-demo-native</c>'s library: <c>CROSSDOCK_ARCH_RPC_DEMO_NATIVE</c>, or <c>arch/target/debug</c> in
    /// this repository; null when it is not built.
    /// </summary>
    public static string? NativeLibrary()
    {
        if (Environment.GetEnvironmentVariable("CROSSDOCK_ARCH_RPC_DEMO_NATIVE") is { Length: > 0 } p)
        {
            return File.Exists(p) ? p : null;
        }

        var file = OperatingSystem.IsWindows() ? "arch_rpc_demo_native.dll"
            : OperatingSystem.IsMacOS() ? "libarch_rpc_demo_native.dylib"
            : "libarch_rpc_demo_native.so";
        var lib = RepositoryRoot() is { } root ? Path.Combine(root, "arch", "target", "debug", file) : null;
        return lib is not null && File.Exists(lib) ? lib : null;
    }

    /// <summary>
    /// The in-process binding in strict mode, as in a test host (decision 21): each request and reply round-trips
    /// through cxw, so a decimal reads back at the codec's scale, as it does over a channel.
    /// </summary>
    public static RpcBindings StrictBindings() => new() { LocalOptions = new RpcLocalOptions { StrictMode = true } };

    /// <summary>Runs <see cref="Checks"/> on the <c>IItemCatalog</c> a host resolves from <paramref name="bindings"/>.</summary>
    public static async Task<(bool Ok, string Type, string Output)> ChecksThroughAsync(RpcBindings bindings)
    {
        var services = new ServiceCollection().AddItemCatalogImplementation<DemoCatalog>().AddItemCatalog(bindings);
        await using var sp = services.BuildServiceProvider(new ServiceProviderOptions { ValidateScopes = true });
        await using var scope = sp.CreateAsyncScope();
        var catalog = scope.ServiceProvider.GetRequiredService<IItemCatalog>();
        var output = new StringWriter();
        var ok = await Checks.RunAsync(catalog, output);
        return (ok, catalog.GetType().Name, output.ToString());
    }

    private static async Task<bool> SameTestAsync(TextWriter output)
    {
        output.WriteLine("Scene 1: one test, three bindings. The caller resolves IItemCatalog from the binding table only.");
        await using var server = await DemoServer.StartAsync(0);
        var bindings = new List<(string Name, RpcBindings Bindings)>
        {
            ("local (in-process, strict)", StrictBindings().Local(ItemCatalogRegistration.ServiceName)),
            ($"remote {server.Binary.ToString().TrimEnd('/')} (h2c loopback)", new RpcBindings().Remote(ItemCatalogRegistration.ServiceName, server.Binary)),
        };
        if (NativeLibrary() is { } lib)
        {
            bindings.Add(($"native {Path.GetFileName(lib)} (Rust, rpc-ffi/1)", new RpcBindings().UseNativeRpc().Native(ItemCatalogRegistration.ServiceName, lib)));
        }
        else
        {
            output.WriteLine("(native skipped: build arch-rpc-demo-native with `cargo build -p arch-rpc-demo-native` in arch/)");
        }

        var ok = true;
        string? first = null;
        foreach (var (name, b) in bindings)
        {
            var (passed, type, text) = await ChecksThroughAsync(b);
            output.WriteLine();
            output.WriteLine($"binding {name} -> {type}");
            output.Write(text);
            first ??= text;
            var same = text == first;
            output.WriteLine(same ? "identical to the first binding's output" : "DIFFERENT from the first binding's output");
            ok &= passed && same;
        }

        return ok && bindings.Count == 3;
    }

    [SuppressMessage("Crossdock.Rpc", "CXRPC001", Justification = "Makes the same refused call once per path (remote and in-process), to show both refuse it.")]
    private static async Task<bool> RefusedAsync(TextWriter output)
    {
        output.WriteLine("Scene 2: a call with 5 ms left on its deadline, minimum budget 10 ms.");

        // A loopback listener that only counts connections: a sent call would open one.
        using var listener = new TcpListener(IPAddress.Loopback, 0);
        listener.Start();
        var address = new Uri($"http://127.0.0.1:{((IPEndPoint)listener.LocalEndpoint).Port}");
        var budget = TimeSpan.FromMilliseconds(10);
        var reached = 0;
        var paths = new (string Name, IItemCatalog Catalog)[]
        {
            ($"remote {address.ToString().TrimEnd('/')}", new ItemCatalogClient(new RpcChannel(address, new RpcChannelOptions { MinBudget = budget }))),
            ("local", new ItemCatalogLocal(new ReachedCatalog(() => reached++), new RpcLocalOptions { MinBudget = budget })),
        };
        var ok = true;
        foreach (var (name, catalog) in paths)
        {
            // Warm-up with an already-expired deadline: it runs the same code up to the refusal, so the first JIT
            // compilation of that code doesn't spend the 5 ms below. It sends nothing either.
            using (RpcScope.Begin(TimeSpan.Zero))
            {
                try
                {
                    await catalog.GetBySkuAsync(DemoCatalog.Sku);
                }
                catch (RpcException)
                {
                }
            }

            output.WriteLine();
            output.WriteLine($"{name}: GetBySkuAsync(\"{DemoCatalog.Sku}\") with RpcScope.Begin(5 ms)");
            using (RpcScope.Begin(TimeSpan.FromMilliseconds(5)))
            {
                try
                {
                    await catalog.GetBySkuAsync(DemoCatalog.Sku);
                    output.WriteLine("  FAIL: the call ran");
                    ok = false;
                }
                catch (RpcException e)
                {
                    output.WriteLine($"  {e.Status} ({(int)e.Status}): {e.Detail}");
                    ok &= e.Status == RpcStatus.DeadlineExceeded;
                }
            }

            var opened = listener.Pending();
            output.WriteLine(name.StartsWith("remote", StringComparison.Ordinal)
                ? $"  connections the server saw: {(opened ? "at least 1" : "0")}"
                : $"  calls that reached the implementation: {reached}");
            ok &= !opened;
        }

        return ok && reached == 0;
    }

    /// <summary>The demo catalog, reporting each call that reaches it.</summary>
    private sealed class ReachedCatalog(Action reached) : IItemCatalog
    {
        private readonly DemoCatalog _inner = new();

        public Task<Crossdock.Kernel.Result<Item, Crossdock.Kernel.Error<CatalogErrorCode>>> GetByIdAsync(ItemId id, CancellationToken cancellationToken = default)
        {
            reached();
            return _inner.GetByIdAsync(id, cancellationToken);
        }

        public Task<Crossdock.Kernel.Result<Item, Crossdock.Kernel.Error<CatalogErrorCode>>> GetBySkuAsync(string sku, CancellationToken cancellationToken = default)
        {
            reached();
            return _inner.GetBySkuAsync(sku, cancellationToken);
        }

        public Task<Crossdock.Kernel.Result<ItemBatch, Crossdock.Kernel.Error<CatalogErrorCode>>> GetManyBySkuAsync(IReadOnlyList<string> skus, CancellationToken cancellationToken = default)
        {
            reached();
            return _inner.GetManyBySkuAsync(skus, cancellationToken);
        }

        public Task<Crossdock.Kernel.Result<Crossdock.Kernel.Page<Item>, Crossdock.Kernel.Error<CatalogErrorCode>>> ListItemsAsync(string? cursor, int limit, CancellationToken cancellationToken = default)
        {
            reached();
            return _inner.ListItemsAsync(cursor, limit, cancellationToken);
        }

        public Task<Crossdock.Kernel.Result<ConversionResult, Crossdock.Kernel.Error<ConversionErrorCode>>> ConvertAsync(ItemId itemId, decimal quantity, string from, string to, CancellationToken cancellationToken = default)
        {
            reached();
            return _inner.ConvertAsync(itemId, quantity, from, to, cancellationToken);
        }

        public Task<Crossdock.Kernel.Result<ConversionResult, Crossdock.Kernel.Error<ConversionErrorCode>>> ConvertBySkuAsync(string sku, decimal quantity, string from, string to, CancellationToken cancellationToken = default)
        {
            reached();
            return _inner.ConvertBySkuAsync(sku, quantity, from, to, cancellationToken);
        }
    }

    private const string ChattyCSharp = """
        using System.Collections.Generic;
        using System.Threading.Tasks;
        using Crossdock.Pim.Contracts;

        public static class Orders
        {
            public static async Task PriceLinesAsync(IItemCatalog catalog, IReadOnlyList<string> skus)
            {
                foreach (var sku in skus)
                {
                    var item = await catalog.GetBySkuAsync(sku);
                }
            }
        }
        """;

    private const string BatchCSharp = """
        using System.Collections.Generic;
        using System.Threading.Tasks;
        using Crossdock.Pim.Contracts;

        public static class Orders
        {
            public static async Task PriceLinesAsync(IItemCatalog catalog, IReadOnlyList<string> skus)
            {
                var items = await catalog.GetManyBySkuAsync(skus);
            }
        }
        """;

    private const string ChattyRust = """
        use contract_pim_wire::ItemCatalogClient;

        pub async fn price_lines<C: arch_wire::Channel>(c: &ItemCatalogClient<C>, ctx: &arch_wire::CallContext, skus: Vec<String>) {
            for sku in skus {
                let _ = c.get_by_sku(ctx, sku).await;
            }
        }
        """;

    private const string BatchRust = """
        use contract_pim_wire::ItemCatalogClient;

        pub async fn price_lines<C: arch_wire::Channel>(c: &ItemCatalogClient<C>, ctx: &arch_wire::CallContext, skus: Vec<String>) {
            let _ = c.get_many_by_sku(ctx, skus).await;
        }
        """;

    /// <summary>
    /// Scene 3: the loop in C#, built with <c>dotnet build</c> in a project under this demo's <c>obj/</c>, so the
    /// repository's <c>Directory.Build.props</c> adds the analyzer as it does for every project (decision 37); and the
    /// same loop in Rust, checked by <c>arch-chatty</c> on a throwaway repository holding the real generated
    /// <c>contract-pim-wire</c>.
    /// </summary>
    private static async Task<bool> ChattyAsync(TextWriter output)
    {
        if (RepositoryRoot() is not { } root)
        {
            output.WriteLine("Scene 3 runs from a build inside the repository.");
            return false;
        }

        output.WriteLine("Scene 3: a loop over GetBySkuAsync fails the build, in C# and in Rust.");
        var ok = true;

        var project = Path.Combine(root, "demos", "Crossdock.Rpc.Demo", "obj", "chatty-demo");
        Directory.CreateDirectory(project);
        await File.WriteAllTextAsync(Path.Combine(project, "Orders.csproj"), $"""
            <Project Sdk="Microsoft.NET.Sdk">
              <PropertyGroup>
                <TargetFramework>net10.0</TargetFramework>
                <Nullable>enable</Nullable>
                <NoWarn>CS0168;CS0219</NoWarn>
              </PropertyGroup>
              <ItemGroup>
                <ProjectReference Include="{Path.Combine(root, "src", "Crossdock.Pim.Contracts", "Crossdock.Pim.Contracts.csproj")}" />
              </ItemGroup>
            </Project>
            """);
        foreach (var (label, code, expectOk) in new[] { ("loop", ChattyCSharp, false), ("batch", BatchCSharp, true) })
        {
            await File.WriteAllTextAsync(Path.Combine(project, "Orders.cs"), code);
            output.WriteLine();
            output.WriteLine($"C#, the {label}: {(expectOk ? "await catalog.GetManyBySkuAsync(skus)" : "foreach (var sku in skus) await catalog.GetBySkuAsync(sku)")}");
            output.WriteLine("$ dotnet build Orders.csproj");
            var (code2, text) = await RunAsync("dotnet", ["build", Path.Combine(project, "Orders.csproj"), "-nologo", "-clp:NoSummary", "-v:q"], project);
            foreach (var line in text.Split('\n').Select(l => l.TrimEnd()).Where(l => l.Contains("CXRPC", StringComparison.Ordinal)).Distinct())
            {
                output.WriteLine("  " + Shorten(line, project));
            }

            output.WriteLine($"  exit code {code2}: build {(code2 == 0 ? "succeeded" : "FAILED")}");
            ok &= code2 == (expectOk ? 0 : 1);
        }

        var repo = Path.Combine(Path.GetTempPath(), $"arch-chatty-demo-{Environment.ProcessId}");
        try
        {
            WriteRustRepository(root, repo);
            foreach (var (label, code, expectOk) in new[] { ("loop", ChattyRust, false), ("batch", BatchRust, true) })
            {
                await File.WriteAllTextAsync(Path.Combine(repo, "arch", "crates", "orders", "src", "lib.rs"), code);
                output.WriteLine();
                output.WriteLine($"Rust, the {label}: {(expectOk ? "c.get_many_by_sku(ctx, skus).await" : "for sku in skus { c.get_by_sku(ctx, sku).await }")}");
                output.WriteLine("$ arch-chatty check");
                var (code2, text) = await RunAsync(
                    "cargo",
                    ["run", "-q", "--manifest-path", Path.Combine(root, "arch", "Cargo.toml"), "-p", "arch-chatty", "--locked", "--", "check", "--root", repo],
                    Path.Combine(root, "arch"));
                foreach (var line in text.Split('\n').Select(l => l.TrimEnd()).Where(l => l.Length > 0))
                {
                    output.WriteLine("  " + line);
                }

                output.WriteLine($"  exit code {code2}: check {(code2 == 0 ? "passed" : code2 == 1 ? "FAILED" : "could not run")}");
                ok &= code2 == (expectOk ? 0 : 1);
            }
        }
        finally
        {
            Directory.Delete(repo, recursive: true);
        }

        return ok;
    }

    /// <summary>A throwaway repository: the real generated <c>contract-pim-wire</c> sources and a crate that uses it.</summary>
    private static void WriteRustRepository(string root, string repo)
    {
        void Write(string rel, string text)
        {
            var path = Path.Combine(repo, rel);
            Directory.CreateDirectory(Path.GetDirectoryName(path)!);
            File.WriteAllText(path, text);
        }

        static string Package(string name, string deps) =>
            $"[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[package.metadata.policy]\nlayer = \"test\"\n\n[dependencies]\n{deps}";

        Write("arch/Cargo.toml", "[workspace]\nresolver = \"3\"\nmembers = [\"contracts/*\", \"crates/*\"]\n");
        Write("arch/Cargo.lock", "version = 4\n");
        Write("arch/contracts/pim-wire/Cargo.toml", Package("contract-pim-wire", ""));
        foreach (var file in Directory.GetFiles(Path.Combine(root, "arch", "contracts", "pim-wire", "src"), "*.rs"))
        {
            Write($"arch/contracts/pim-wire/src/{Path.GetFileName(file)}", File.ReadAllText(file));
        }

        Write("arch/crates/orders/Cargo.toml", Package("orders", "contract-pim-wire = { path = \"../../contracts/pim-wire\" }\n"));
        Write("arch/crates/orders/src/lib.rs", "");
    }

    private static string Shorten(string line, string project)
    {
        line = line.Replace(project + Path.DirectorySeparatorChar, "", StringComparison.Ordinal);
        var bracket = line.LastIndexOf(" [", StringComparison.Ordinal);
        return bracket > 0 ? line[..bracket] : line;
    }

    private static async Task<(int Code, string Output)> RunAsync(string file, string[] args, string cwd)
    {
        var info = new ProcessStartInfo(file)
        {
            WorkingDirectory = cwd,
            RedirectStandardOutput = true,
            RedirectStandardError = true,
        };
        foreach (var a in args)
        {
            info.ArgumentList.Add(a);
        }

        using var p = Process.Start(info) ?? throw new InvalidOperationException($"could not start {file}");
        var stdout = p.StandardOutput.ReadToEndAsync();
        var stderr = p.StandardError.ReadToEndAsync();
        await p.WaitForExitAsync();
        // Colors a child prints would carry over into the lines this scene picks out, so they are removed.
        return (p.ExitCode, System.Text.RegularExpressions.Regex.Replace(await stdout + await stderr, "\u001b\\[[0-9;]*m", ""));
    }
}
