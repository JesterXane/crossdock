using System.Reflection;
using System.Text.RegularExpressions;
using Crossdock.Kernel;

namespace Crossdock.ContractIdl.Tests;

/// <summary>
/// ARCH 2's C# snapshots (decision 26; wiki ARCH-Contract-IDL-Format, "Snapshots and version bumps"). Each contract
/// package's hand-written public surface is pinned in <c>contracts/&lt;package&gt;.cs.api</c>, whose first line is the
/// package version it was written at; a difference fails unless that version is older than the package's, which shows
/// the package was bumped. <c>Crossdock.Wire</c>, a Chassis library with no <c>.cxi</c>, is pinned in
/// <c>src/Crossdock.Wire/wire.cs.api</c> with no version: any change fails until the file is rewritten and reviewed.
/// <c>CROSSDOCK_SNAPSHOT_WRITE=1</c> rewrites the files.
/// </summary>
public partial class SurfaceSnapshotTests
{
    /// <summary>
    /// Every contract package, read from <c>contracts/*.cxi</c> (ARCH 5, JAM-672), so a new package cannot go
    /// unpinned: its assembly must be referenced by this project, or loading it fails the test.
    /// </summary>
    public static TheoryData<string, string> Packages
    {
        get
        {
            var data = new TheoryData<string, string>();
            foreach (var file in Directory.GetFiles(Path.Combine(Repo.Root, "contracts"), "*.cxi").Order(StringComparer.Ordinal))
            {
                var package = Path.GetFileNameWithoutExtension(file);
                data.Add(package, AssemblyName(package));
            }

            return data;
        }
    }

    /// <summary>
    /// A package's C# assembly, as arch-idlgen names it (wiki ARCH-Contract-IDL-Format, "Generated code"):
    /// <c>Crossdock.Kernel</c> for the Kernel, otherwise <c>Crossdock.&lt;Package&gt;.Contracts</c> with each
    /// snake-case part capitalized.
    /// </summary>
    public static string AssemblyName(string package) =>
        package == "kernel"
            ? "Crossdock.Kernel"
            : "Crossdock." + string.Concat(package.Split('_').Select(p => char.ToUpperInvariant(p[0]) + p[1..])) + ".Contracts";

    [Fact]
    public void Packages_are_read_from_the_contracts_folder()
    {
        var packages = Packages.Select(row => (string)row[0]).ToList();
        Assert.Contains("kernel", packages);
        Assert.Contains("pim", packages);
        Assert.Equal("Crossdock.SampleBase.Contracts", AssemblyName("sample_base"));
    }

    [Theory]
    [MemberData(nameof(Packages))]
    public void A_package_s_hand_written_surface_matches_its_snapshot_or_its_version_was_bumped(string package, string assembly)
    {
        var version = PackageVersion(package);
        var path = Path.Combine(Repo.Root, "contracts", $"{package}.cs.api");
        var surface = PublicSurface.Of(Assembly.Load(assembly));
        if (Write)
        {
            File.WriteAllText(path, string.Join("\n", surface.Prepend($"version {Text(version)}")) + "\n");
            return;
        }

        var lines = ReadLines(path);
        var header = VersionLine().Match(lines.FirstOrDefault() ?? "");
        Assert.True(header.Success, $"{path} must start with 'version <major>.<minor>.<patch>'");
        var written = Parse(header);
        Assert.True(Compare(written, version) <= 0, $"{path} was written at {Text(written)}, newer than the package's {Text(version)}");
        if (Compare(written, version) < 0)
            return; // the package was bumped since the snapshot; the next snapshot records the new surface

        Assert.Equal(lines.Skip(1), surface);
    }

    [Fact]
    public void Wire_s_public_surface_matches_its_snapshot()
    {
        var path = Path.Combine(Repo.Root, "src", "Crossdock.Wire", "wire.cs.api");
        var surface = PublicSurface.Of(Assembly.Load("Crossdock.Wire"));
        if (Write)
        {
            File.WriteAllText(path, string.Join("\n", surface) + "\n");
            return;
        }

        Assert.Equal(ReadLines(path), surface);
    }

    /// <summary>
    /// ARCH 2 decision 20: the Kernel's exact list of public types. A shared kernel couples every context, so a type is
    /// added or removed only by changing this list in a reviewed pull request, together with <c>contracts/kernel.changes</c>.
    /// </summary>
    [Fact]
    public void The_Kernel_holds_exactly_its_allowed_types()
    {
        string[] allowed =
        [
            "Crossdock.Kernel.BatchApiAttribute",
            "Crossdock.Kernel.CacheHintAttribute",
            "Crossdock.Kernel.CommandAttribute",
            "Crossdock.Kernel.ContractFieldAttribute",
            "Crossdock.Kernel.Error<C>",
            "Crossdock.Kernel.IdempotencyKey",
            "Crossdock.Kernel.Money",
            "Crossdock.Kernel.Page<T>",
            "Crossdock.Kernel.Quantity",
            "Crossdock.Kernel.Result<T, TError>",
        ];
        var actual = typeof(Result<,>).Assembly.GetExportedTypes().Select(PublicSurface.Name).Order(StringComparer.Ordinal);
        Assert.Equal(allowed, actual);
    }

    private static bool Write => Environment.GetEnvironmentVariable("CROSSDOCK_SNAPSHOT_WRITE") == "1";

    private static List<string> ReadLines(string path) =>
        File.ReadAllText(path).Replace("\r\n", "\n").Split('\n').Where(l => l.Length > 0).ToList();

    private static int[] PackageVersion(string package)
    {
        var source = File.ReadAllText(Path.Combine(Repo.Root, "contracts", $"{package}.cxi"));
        var match = PackageLine().Match(source);
        Assert.True(match.Success, $"contracts/{package}.cxi has no package line");
        return Parse(match);
    }

    private static int[] Parse(Match m) =>
        [int.Parse(m.Groups[1].Value), int.Parse(m.Groups[2].Value), int.Parse(m.Groups[3].Value)];

    private static int Compare(int[] a, int[] b) =>
        a.Zip(b).Select(p => p.First.CompareTo(p.Second)).FirstOrDefault(c => c != 0);

    private static string Text(int[] v) => string.Join('.', v);

    [GeneratedRegex(@"^version (\d+)\.(\d+)\.(\d+)$")]
    private static partial Regex VersionLine();

    [GeneratedRegex(@"(?m)^package \w+ (\d+)\.(\d+)\.(\d+);")]
    private static partial Regex PackageLine();
}

/// <summary>The repository root: the nearest folder above the test binaries that holds <c>Crossdock.slnx</c>.</summary>
internal static class Repo
{
    public static string Root { get; } = Find();

    private static string Find()
    {
        for (var dir = new DirectoryInfo(AppContext.BaseDirectory); dir is not null; dir = dir.Parent)
        {
            if (File.Exists(Path.Combine(dir.FullName, "Crossdock.slnx")))
                return dir.FullName;
        }

        throw new InvalidOperationException("Crossdock.slnx not found above " + AppContext.BaseDirectory);
    }
}
