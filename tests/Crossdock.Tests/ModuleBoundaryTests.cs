using System.Xml.Linq;

namespace Crossdock.Tests;

public class ModuleBoundaryTests
{
    private static readonly string[] AllowedModuleReferences = ["Crossdock.Contracts", "Crossdock.Infrastructure", "Crossdock.Eventing"];

    // Modules may reference Contracts, Infrastructure and Eventing. Modules may not reference each other.
    [Fact]
    public void Modules_reference_only_Contracts_Infrastructure_and_Eventing()
    {
        var projects = Directory.GetFiles(Path.Combine(RepoRoot.Find(), "src", "Modules"), "*.csproj", SearchOption.AllDirectories);

        Assert.Equal(7, projects.Length);

        foreach (var project in projects)
            Assert.All(ProjectReferences(project), r => Assert.Contains(r, AllowedModuleReferences));
    }

    // Eventing carries events between modules: it references Contracts and Infrastructure, never a module.
    [Fact]
    public void Eventing_references_only_Contracts_and_Infrastructure()
    {
        var project = Path.Combine(RepoRoot.Find(), "src", "Crossdock.Eventing", "Crossdock.Eventing.csproj");

        Assert.Equal(["Crossdock.Contracts", "Crossdock.Infrastructure"], ProjectReferences(project).Order(StringComparer.Ordinal));
    }

    // Infrastructure is cross-cutting technical code: it never references a module (or anything else in the repo).
    [Fact]
    public void Infrastructure_references_no_project()
    {
        var project = Path.Combine(RepoRoot.Find(), "src", "Crossdock.Infrastructure", "Crossdock.Infrastructure.csproj");

        Assert.Empty(ProjectReferences(project));
    }

    // .csproj paths use '\' on every OS; Linux doesn't treat it as a separator, so normalize first.
    private static IEnumerable<string> ProjectReferences(string project) =>
        XDocument.Load(project)
            .Descendants("ProjectReference")
            .Select(r => Path.GetFileNameWithoutExtension(r.Attribute("Include")!.Value.Replace('\\', '/')));
}
