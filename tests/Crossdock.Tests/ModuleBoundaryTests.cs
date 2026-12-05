using System.Xml.Linq;

namespace Crossdock.Tests;

public class ModuleBoundaryTests
{
    // Modules may reference Contracts. Modules may not reference each other.
    [Fact]
    public void Modules_reference_only_Contracts()
    {
        var modulesDir = Path.Combine(FindRepoRoot(), "src", "Modules");
        var projects = Directory.GetFiles(modulesDir, "*.csproj", SearchOption.AllDirectories);

        Assert.Equal(5, projects.Length);

        foreach (var project in projects)
        {
            // .csproj paths use '\' on every OS; Linux doesn't treat it as a separator, so normalize first.
            var references = XDocument.Load(project)
                .Descendants("ProjectReference")
                .Select(r => Path.GetFileNameWithoutExtension(r.Attribute("Include")!.Value.Replace('\\', '/')));

            Assert.All(references, r => Assert.Equal("Crossdock.Contracts", r));
        }
    }

    private static string FindRepoRoot()
    {
        var dir = new DirectoryInfo(AppContext.BaseDirectory);
        while (dir is not null && !File.Exists(Path.Combine(dir.FullName, "Crossdock.slnx")))
            dir = dir.Parent;
        return dir?.FullName ?? throw new InvalidOperationException("Crossdock.slnx not found.");
    }
}
