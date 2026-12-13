using System.Diagnostics;

namespace Crossdock.Orm.Generated.Tests;

// The MSBuild target itself (JAM-963 decisions 5 to 8): a fixture project inside the repository, so MSBuild imports
// the root Directory.Build.targets, built with `dotnet build` again and again.
[Trait("Toolchain", "Rust")]
public sealed class TargetTests : IDisposable
{
    private const string Schema = """
        format 1

        /// The fixture's schema.
        schema shop

        /// A product.
        table product {
          sku   text  key
          name  text
        }

        /// A product by its SKU.
        query product_by_sku(sku text) returns product = `SELECT * FROM product WHERE sku = $sku`

        """;

    private readonly string _dir;
    private readonly string _dotnet;

    public TargetTests()
    {
        _dir = Path.Combine(Paths.RepoRoot, "tests", "Crossdock.Orm.Generated.Tests", "obj", "fixtures",
            Guid.NewGuid().ToString("N"));
        Directory.CreateDirectory(_dir);
        _dotnet = FindDotnet();
        var orm = Path.Combine(AppContext.BaseDirectory, "Crossdock.Orm.dll");
        File.WriteAllText(Path.Combine(_dir, "Fixture.csproj"), $"""
            <Project Sdk="Microsoft.NET.Sdk">
              <PropertyGroup>
                <TargetFramework>net10.0</TargetFramework>
                <Nullable>enable</Nullable>
                <RootNamespace>Fixture</RootNamespace>
              </PropertyGroup>
              <ItemGroup>
                <OrmSchema Include="shop.cxs" />
                <Reference Include="Crossdock.Orm" HintPath="{orm}" />
              </ItemGroup>
            </Project>
            """);
        File.WriteAllText(SchemaPath, Schema);
        // A small use of the generated code, so the build fails if the generated file is missing.
        File.WriteAllText(Path.Combine(_dir, "Use.cs"), """
            namespace Fixture;

            public static class Use
            {
                public static string Name(Orm.Product p) => p.Name;
            }
            """);
    }

    public void Dispose()
    {
        try
        {
            Directory.Delete(_dir, recursive: true);
        }
        catch (IOException)
        {
            // A build server may still hold a file; the folder is under obj/ and is cleaned with it.
        }
    }

    private string SchemaPath => Path.Combine(_dir, "shop.cxs");

    private string Generated => Path.Combine(_dir, "obj", "Debug", "net10.0", "orm", "shop.g.cs");

    private string Stamp => Path.Combine(_dir, "obj", "Debug", "net10.0", "orm", "shop.cxs.stamp");

    /// <summary>The dotnet host: DOTNET_HOST_PATH, else DOTNET_ROOT, else the first on PATH.</summary>
    private static string FindDotnet()
    {
        var exe = OperatingSystem.IsWindows() ? "dotnet.exe" : "dotnet";
        if (Environment.GetEnvironmentVariable("DOTNET_HOST_PATH") is { Length: > 0 } host && File.Exists(host))
        {
            return host;
        }
        if (Environment.GetEnvironmentVariable("DOTNET_ROOT") is { Length: > 0 } root && File.Exists(Path.Combine(root, exe)))
        {
            return Path.Combine(root, exe);
        }
        foreach (var dir in (Environment.GetEnvironmentVariable("PATH") ?? "").Split(Path.PathSeparator))
        {
            if (dir.Length > 0 && File.Exists(Path.Combine(dir, exe)))
            {
                return Path.Combine(dir, exe);
            }
        }
        throw new InvalidOperationException("dotnet was not found");
    }

    /// <summary>PATH without the folders that hold cargo (the shell Exec runs, sh or cmd.exe, stays reachable).</summary>
    private static string PathWithoutCargo()
    {
        var exe = OperatingSystem.IsWindows() ? "cargo.exe" : "cargo";
        var dirs = (Environment.GetEnvironmentVariable("PATH") ?? "").Split(Path.PathSeparator)
            .Where(d => d.Length > 0 && !File.Exists(Path.Combine(d, exe)));
        return string.Join(Path.PathSeparator, dirs);
    }

    private (int Exit, string Output) Build(string? path = null, Dictionary<string, string>? env = null)
    {
        var start = new ProcessStartInfo(_dotnet)
        {
            WorkingDirectory = _dir,
            RedirectStandardOutput = true,
            RedirectStandardError = true,
        };
        foreach (var a in new[] { "build", "Fixture.csproj", "-nologo", "-nodeReuse:false", "-p:UseSharedCompilation=false" })
        {
            start.ArgumentList.Add(a);
        }
        if (path is not null)
        {
            start.Environment["PATH"] = path;
        }
        foreach (var (k, v) in env ?? [])
        {
            start.Environment[k] = v;
        }
        using var p = Process.Start(start)!;
        var stdout = p.StandardOutput.ReadToEndAsync();
        var stderr = p.StandardError.ReadToEndAsync();
        p.WaitForExit();
        return (p.ExitCode, stdout.Result + stderr.Result);
    }

    [Fact]
    public void It_generates_skips_regenerates_and_fails_located()
    {
        var (exit, output) = Build();
        Assert.True(exit == 0, output);
        Assert.Contains("public sealed partial class Product", File.ReadAllText(Generated));
        var written = File.GetLastWriteTimeUtc(Generated);
        var stamped = File.GetLastWriteTimeUtc(Stamp);

        // Nothing changed: the compiler doesn't run.
        (exit, output) = Build();
        Assert.True(exit == 0, output);
        Assert.Equal(written, File.GetLastWriteTimeUtc(Generated));
        Assert.Equal(stamped, File.GetLastWriteTimeUtc(Stamp));

        // Touched but not changed: still skipped, because the stamp holds hashes, not times.
        File.SetLastWriteTimeUtc(SchemaPath, DateTime.UtcNow.AddMinutes(1));
        (exit, output) = Build();
        Assert.True(exit == 0, output);
        Assert.Equal(written, File.GetLastWriteTimeUtc(Generated));

        // Changed: regenerated.
        File.WriteAllText(SchemaPath, Schema.Replace("  name  text", "  name  text\n  size  int32"));
        (exit, output) = Build();
        Assert.True(exit == 0, output);
        Assert.Contains("public int Size", File.ReadAllText(Generated));

        // Refused: the build fails with the error located in the schema file, and no stamp is left.
        File.WriteAllText(SchemaPath, Schema.Replace("WHERE sku = $sku", "WHERE skew = $sku"));
        (exit, output) = Build();
        Assert.NotEqual(0, exit);
        Assert.Matches(@"shop\.cxs\(13,\d+\): error ORM-query-bind: CQ-", output);
        Assert.DoesNotContain("ORM-toolchain", output);
        Assert.DoesNotContain("MSB3073", output);
        Assert.DoesNotContain("Fixture -> ", output); // the build stopped before compiling the stale code
        Assert.False(File.Exists(Stamp));

        // Fixed: builds again.
        File.WriteAllText(SchemaPath, Schema);
        (exit, output) = Build();
        Assert.True(exit == 0, output);
        Assert.True(File.Exists(Stamp));
    }

    [Fact]
    public void A_missing_cargo_is_one_located_error()
    {
        var (exit, output) = Build(PathWithoutCargo());
        Assert.NotEqual(0, exit);
        Assert.Contains("error ORM-toolchain: cargo was not found", output);
        Assert.Contains("Setup-and-Run", output);
    }

    [Fact]
    public void A_missing_pinned_toolchain_is_one_error_that_quotes_rustup()
    {
        var (exit, output) = Build(env: new() { ["RUSTUP_TOOLCHAIN"] = "crossdock-missing-toolchain" });
        Assert.NotEqual(0, exit);
        Assert.Contains("error ORM-toolchain: cargo was not found or could not run (cargo --version: ", output);
        Assert.Contains("crossdock-missing-toolchain", output);
        Assert.Contains("1 Error(s)", output);
    }

    [Fact]
    public void A_cargo_failure_before_the_compiler_shows_cargo_and_stops()
    {
        // A rustc that doesn't exist: cargo --version still works, but cargo run fails (exit 101) when it asks rustc
        // for its version, before the compiler runs. The same on every OS.
        var missing = Path.Combine(_dir, OperatingSystem.IsWindows() ? "no-rustc.exe" : "no-rustc");
        var (exit, output) = Build(env: new() { ["RUSTC"] = missing });
        Assert.NotEqual(0, exit);
        Assert.Contains("could not execute process", output); // cargo's own message, shown by _OrmReport
        Assert.Matches(@"error ORM-toolchain: cargo failed with exit code \d+ before orm-codegen-cli could check the file", output);
        Assert.Contains("1 Error(s)", output);
        Assert.DoesNotContain("Fixture -> ", output);
        Assert.False(File.Exists(Stamp));
    }

    [Fact]
    public void A_project_without_schema_files_is_untouched()
    {
        File.WriteAllText(Path.Combine(_dir, "Fixture.csproj"),
            File.ReadAllText(Path.Combine(_dir, "Fixture.csproj")).Replace("<OrmSchema Include=\"shop.cxs\" />", ""));
        File.Delete(Path.Combine(_dir, "Use.cs"));
        // No cargo needed.
        var (exit, output) = Build(PathWithoutCargo());
        Assert.True(exit == 0, output);
        Assert.False(Directory.Exists(Path.Combine(_dir, "obj", "Debug", "net10.0", "orm")));
    }
}
