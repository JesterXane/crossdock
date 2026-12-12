using System.Diagnostics;
using System.Runtime.InteropServices;

namespace Crossdock.CrossDb.Native.Tests;

/// <summary>
/// Runs the C ABI conformance suite through the C# driver (DB 27, wiki CrossDB-C-ABI, "Conformance"): the Rust crate
/// <c>crossdb-abi-conformance</c> plans the step script, <see cref="ConformanceDriver"/> runs it in this process
/// against libcrossdb (built with the test hooks), and the crate compares the transcript. These tests need the Rust
/// toolchain, so they carry the trait <c>Toolchain=Rust</c>; CI runs them in the CrossDB job on every OS, and the
/// .NET job leaves them out.
/// </summary>
[Trait("Toolchain", "Rust")]
public sealed class ConformanceTests
{
    [Theory]
    [InlineData("execute")]
    [InlineData("queue")]
    public void Every_abi_case_passes_through_the_csharp_driver(string mode)
    {
        Library.Load();
        var dir = Path.Combine(Path.GetTempPath(), $"crossdb-cs-conformance-{Environment.ProcessId}-{mode}");
        if (Directory.Exists(dir))
        {
            Directory.Delete(dir, recursive: true);
        }
        try
        {
            var script = Cargo.Run(["run", "-q", "-p", "crossdb-abi-conformance", "--locked", "--", "plan", mode, dir]);
            var transcript = new StringWriter { NewLine = "\n" };
            ConformanceDriver.Run(new StringReader(script), transcript);
            var verdict = Cargo.Run(["run", "-q", "-p", "crossdb-abi-conformance", "--locked", "--", "compare", mode],
                transcript.ToString());
            Assert.StartsWith("crossdb-abi-conformance: OK.", verdict);
        }
        finally
        {
            if (Directory.Exists(dir))
            {
                Directory.Delete(dir, recursive: true);
            }
        }
    }
}

/// <summary>Finds cargo and the repo's CrossDB workspace, and runs cargo there.</summary>
internal static class Cargo
{
    public static string Workspace { get; } = FindWorkspace();

    private static string FindWorkspace()
    {
        for (var d = new DirectoryInfo(AppContext.BaseDirectory); d != null; d = d.Parent)
        {
            if (File.Exists(Path.Combine(d.FullName, "Crossdock.slnx")))
            {
                return Path.Combine(d.FullName, "crossdb");
            }
        }
        throw new InvalidOperationException("Crossdock.slnx not found above " + AppContext.BaseDirectory);
    }

    /// <summary>The CARGO variable if set, else cargo on PATH.</summary>
    private static string Exe => Environment.GetEnvironmentVariable("CARGO") ?? "cargo";

    /// <summary>Runs cargo in the workspace; returns its standard output, or fails with its standard error.</summary>
    public static string Run(string[] args, string? input = null)
    {
        var info = new ProcessStartInfo(Exe)
        {
            WorkingDirectory = Workspace,
            RedirectStandardInput = true,
            RedirectStandardOutput = true,
            RedirectStandardError = true,
        };
        foreach (var a in args)
        {
            info.ArgumentList.Add(a);
        }
        using var p = Process.Start(info) ?? throw new InvalidOperationException("cargo did not start");
        var stderr = p.StandardError.ReadToEndAsync();
        var stdout = p.StandardOutput.ReadToEndAsync();
        if (input != null)
        {
            p.StandardInput.Write(input);
        }
        p.StandardInput.Close();
        p.WaitForExit();
        if (p.ExitCode != 0)
        {
            throw new InvalidOperationException(
                $"cargo {string.Join(' ', args)} exited with {p.ExitCode}:\n{stderr.Result}{stdout.Result}");
        }
        return stdout.Result;
    }
}

/// <summary>Builds libcrossdb with the test hooks once, and points the generated declarations at it.</summary>
internal static class Library
{
    private static readonly Lazy<string> Path_ = new(Build);

    public static void Load() => _ = Path_.Value;

    private static string Build()
    {
        Cargo.Run(["build", "-q", "-p", "crossdb-ffi", "--features", "test-hooks", "--locked"]);
        var target = Environment.GetEnvironmentVariable("CARGO_TARGET_DIR") ?? Path.Combine(Cargo.Workspace, "target");
        var file = OperatingSystem.IsWindows() ? "crossdb.dll"
            : OperatingSystem.IsMacOS() ? "libcrossdb.dylib"
            : "libcrossdb.so";
        var path = Path.Combine(target, "debug", file);
        var handle = NativeLibrary.Load(path);
        NativeLibrary.SetDllImportResolver(typeof(CrossDbNative).Assembly,
            (name, _, _) => name == CrossDbNative.Library ? handle : IntPtr.Zero);
        return path;
    }
}
