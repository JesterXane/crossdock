using System.Diagnostics;
using System.Text.RegularExpressions;

namespace Crossdock.Rpc.Tests;

/// <summary>
/// The Rust demo binary, <c>arch/target/debug/arch-rpc-demo</c> (built with <c>cargo build -p arch-rpc-demo</c> in
/// <c>arch/</c>), or the path in <c>CROSSDOCK_ARCH_RPC_DEMO</c>. The cross-language tests run it as a server
/// (<c>serve</c>) and as a client (<c>call</c>) (decision 53).
/// </summary>
public static partial class RustDemo
{
    /// <summary>The binary, or null when it is not built.</summary>
    public static string? Path { get; } = Find();

    /// <summary>Set in CI, where the binary is built first: a missing binary fails the tests instead of skipping them.</summary>
    public static bool Required => Environment.GetEnvironmentVariable("CROSSDOCK_REQUIRE_RUST_DEMO") == "1";

    private static string? Find()
    {
        if (Environment.GetEnvironmentVariable("CROSSDOCK_ARCH_RPC_DEMO") is { Length: > 0 } p)
        {
            return File.Exists(p) ? p : null;
        }

        for (var d = new DirectoryInfo(AppContext.BaseDirectory); d is not null; d = d.Parent)
        {
            if (File.Exists(System.IO.Path.Combine(d.FullName, "Crossdock.slnx")))
            {
                var exe = System.IO.Path.Combine(d.FullName, "arch", "target", "debug", OperatingSystem.IsWindows() ? "arch-rpc-demo.exe" : "arch-rpc-demo");
                return File.Exists(exe) ? exe : null;
            }
        }

        return null;
    }

    private static string Binary => Path ?? throw new InvalidOperationException(
        "arch-rpc-demo is not built: run `cargo build -p arch-rpc-demo` in arch/, or set CROSSDOCK_ARCH_RPC_DEMO");

    /// <summary>Runs <c>call &lt;service&gt; --addr &lt;addr&gt;</c>; returns its exit code and output.</summary>
    public static async Task<(int Exit, string Output)> CallAsync(string service, Uri addr)
    {
        var psi = new ProcessStartInfo(Binary)
        {
            RedirectStandardOutput = true,
            RedirectStandardError = true,
            UseShellExecute = false,
        };
        foreach (var a in new[] { "call", service, "--addr", $"{addr.Host}:{addr.Port}" })
        {
            psi.ArgumentList.Add(a);
        }

        using var p = Process.Start(psi)!;
        var stdout = p.StandardOutput.ReadToEndAsync();
        var stderr = p.StandardError.ReadToEndAsync();
        using var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(60));
        await p.WaitForExitAsync(timeout.Token);
        return (p.ExitCode, await stdout + await stderr);
    }

    /// <summary>Starts <c>serve</c> on a port the system picks; dispose the result to stop it.</summary>
    public static async Task<Server> ServeAsync()
    {
        var psi = new ProcessStartInfo(Binary)
        {
            RedirectStandardOutput = true,
            RedirectStandardError = true,
            UseShellExecute = false,
        };
        psi.ArgumentList.Add("serve");
        psi.Environment["CROSSDOCK_LISTEN"] = "127.0.0.1:0";
        var p = Process.Start(psi)!;
        _ = p.StandardOutput.ReadToEndAsync();
        using var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(30));
        while (await p.StandardError.ReadLineAsync(timeout.Token) is { } line)
        {
            if (Listening().Match(line) is { Success: true } m)
            {
                _ = p.StandardError.ReadToEndAsync();
                return new Server(p, new Uri($"http://{m.Groups[1].Value}"));
            }
        }

        p.Kill();
        throw new InvalidOperationException("arch-rpc-demo serve ended before it listened");
    }

    [GeneratedRegex(@"listening on (\d+\.\d+\.\d+\.\d+:\d+)")]
    private static partial Regex Listening();

    /// <summary>A running <c>arch-rpc-demo serve</c>.</summary>
    public sealed class Server(Process process, Uri address) : IDisposable
    {
        public Uri Address { get; } = address;

        public void Dispose()
        {
            if (!process.HasExited)
            {
                process.Kill();
                process.WaitForExit();
            }

            process.Dispose();
        }
    }
}

/// <summary>A test that runs the Rust demo binary: skipped when it is not built, unless CI requires it.</summary>
public sealed class RustDemoFactAttribute : FactAttribute
{
    public RustDemoFactAttribute()
    {
        if (RustDemo.Path is null && !RustDemo.Required)
        {
            Skip = "arch-rpc-demo is not built: run `cargo build -p arch-rpc-demo` in arch/";
        }
    }
}

