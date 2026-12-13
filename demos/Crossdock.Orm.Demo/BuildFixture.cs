using System.Diagnostics;
using System.Reflection;

namespace Crossdock.Orm.Demo;

/// <summary>
/// A throwaway project that lists a copy of the Pim module's schema file as an <c>OrmSchema</c> item. It lives under
/// this demo's <c>obj/</c> folder, inside the repository, so MSBuild imports the root <c>Directory.Build.targets</c>
/// and its ORM target, exactly as it does for <c>src/Modules/Crossdock.Pim</c>. It references the
/// <c>Crossdock.Orm.dll</c> next to the demo, so building it never touches the real projects.
/// </summary>
internal sealed partial class BuildFixture : IDisposable
{
    public BuildFixture()
    {
        RepoRoot = typeof(BuildFixture).Assembly.GetCustomAttributes<AssemblyMetadataAttribute>()
            .Single(a => a.Key == "RepoRoot").Value!;
        Dir = Path.Combine(RepoRoot, "demos", "Crossdock.Orm.Demo", "obj", "fixtures", Guid.NewGuid().ToString("N"));
        Directory.CreateDirectory(Dir);
        OriginalSchema = File.ReadAllText(Path.Combine(RepoRoot, "src", "Modules", "Crossdock.Pim", "pim.cxs"))
            .ReplaceLineEndings("\n");
        var orm = Path.Combine(AppContext.BaseDirectory, "Crossdock.Orm.dll");
        File.WriteAllText(ProjectPath, $"""
            <Project Sdk="Microsoft.NET.Sdk">
              <PropertyGroup>
                <TargetFramework>net10.0</TargetFramework>
                <Nullable>enable</Nullable>
                <RootNamespace>Shop</RootNamespace>
              </PropertyGroup>
              <ItemGroup>
                {SchemaItem}
                <Reference Include="Crossdock.Orm" HintPath="{orm}" />
              </ItemGroup>
            </Project>
            """);
        // A use of the generated code, so the compile fails if the generated file is missing.
        File.WriteAllText(Path.Combine(Dir, "Use.cs"), """
            namespace Shop;

            public static class Use
            {
                public static string Sku(Orm.Items item) => item.Sku;
            }
            """);
        WriteSchema(OriginalSchema);
        Dotnet = FindDotnet();
    }

    /// <summary>The line of the project file that turns the target on.</summary>
    public const string SchemaItem = """<OrmSchema Include="pim.cxs" />""";

    public string RepoRoot { get; }

    public string Dir { get; }

    public string Dotnet { get; }

    /// <summary>The Pim module's schema file, as committed.</summary>
    public string OriginalSchema { get; }

    public string ProjectPath => Path.Combine(Dir, "Shop.csproj");

    public string SchemaPath => Path.Combine(Dir, "pim.cxs");

    public string Generated => Path.Combine(Dir, "obj", "Debug", "net10.0", "orm", "pim.g.cs");

    public string Stamp => Path.Combine(Dir, "obj", "Debug", "net10.0", "orm", "pim.cxs.stamp");

    /// <summary>Whether a build has succeeded since the fixture was made.</summary>
    public bool Built { get; private set; }

    public void WriteSchema(string text) => File.WriteAllText(SchemaPath, text);

    /// <summary>A path relative to the fixture, with forward slashes, for display.</summary>
    public string Show(string path) => Path.GetRelativePath(Dir, path).Replace('\\', '/');

    /// <summary>Runs <c>dotnet build</c> on the fixture: no build server, so every build starts the same way.</summary>
    public BuildResult Build()
    {
        var start = new ProcessStartInfo(Dotnet)
        {
            WorkingDirectory = Dir,
            RedirectStandardOutput = true,
            RedirectStandardError = true,
        };
        foreach (var a in new[] { "build", "Shop.csproj", "-nologo", "-nodeReuse:false", "-p:UseSharedCompilation=false" })
        {
            start.ArgumentList.Add(a);
        }
        start.Environment["DOTNET_CLI_TELEMETRY_OPTOUT"] = "1";
        var clock = Stopwatch.StartNew();
        using var p = Process.Start(start)!;
        var stdout = p.StandardOutput.ReadToEndAsync();
        var stderr = p.StandardError.ReadToEndAsync();
        p.WaitForExit();
        clock.Stop();
        // Without color codes (MSBuild colors its output when it thinks a terminal is reading, as under a recorder).
        var output = Ansi().Replace(stdout.Result + stderr.Result, "").Replace(Dir + Path.DirectorySeparatorChar, "");
        // MSBuild logs each error where it happens and again in its summary: keep one of each.
        var errors = output.Split('\n').Select(l => l.Trim()).Where(l => l.Contains(": error ")).Distinct().ToList();
        if (p.ExitCode == 0)
        {
            Built = true;
        }
        return new BuildResult(p.ExitCode, clock.Elapsed, errors, output);
    }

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

    [System.Text.RegularExpressions.GeneratedRegex(@"\e\[[0-9;]*[A-Za-z]")]
    private static partial System.Text.RegularExpressions.Regex Ansi();

    public void Dispose()
    {
        try
        {
            Directory.Delete(Dir, recursive: true);
        }
        catch (IOException)
        {
            // Best effort: the folder is under obj/ and is cleaned with it.
        }
        catch (UnauthorizedAccessException)
        {
            // As above.
        }
    }
}

internal sealed record BuildResult(int Exit, TimeSpan Elapsed, List<string> Errors, string Output)
{
    public string Seconds => $"{Elapsed.TotalSeconds:0.0} s";
}
