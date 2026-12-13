using System.Globalization;
using System.Text.RegularExpressions;

namespace Crossdock.Orm.Demo;

/// <summary>
/// The build, skip and error scenes: <c>dotnet build</c> on a project with the Pim module's schema file, again with
/// nothing changed, and with a bad query (JAM-963 decision 19).
/// </summary>
internal sealed partial class BuildScenes(Narrator n, BuildFixture fixture)
{
    /// <summary>A declared query with a misspelled column, appended to the schema file by the error scene.</summary>
    public const string BadQuery = "query item_by_sku(sku text) returns items = `SELECT * FROM items WHERE skew = $sku`";

    public const string GoodQuery = "query item_by_sku(sku text) returns items = `SELECT * FROM items WHERE sku = $sku`";

    /// <summary>The doc comment the skip scene edits, and its edit.</summary>
    public const string Doc = "/// A sellable item. The BASE level of its pack hierarchy is the each.";

    public const string NewDoc = "/// A sellable item, sold by the each: the BASE level of its pack hierarchy.";

    private int Tables => TableLine().Matches(fixture.OriginalSchema).Count;

    public bool Build()
    {
        n.Title("Scene: build. dotnet build generates C# from the Pim module's schema file");
        n.Step("A project lists its schema file");
        n.Say($"{n.Dim("Shop.csproj")} is an ordinary SDK project in the repository. One item turns the ORM target on:");
        n.Code(BuildFixture.SchemaItem);
        n.Say($"{n.Dim("pim.cxs")} is a copy of {n.Dim("src/Modules/Crossdock.Pim/pim.cxs")}: {Tables} tables.");

        n.Step("dotnet build");
        n.Code("dotnet build Shop.csproj");
        n.Say("Before CoreCompile the target hashes the schema file, finds no stamp, and runs the compiler through cargo.");
        var r = fixture.Build();
        if (!Report(r))
        {
            return false;
        }
        var code = File.ReadAllText(fixture.Generated);
        var classes = ClassLine().Matches(code).Select(m => m.Groups[1].Value).ToList();
        n.Say($"{n.Dim(fixture.Show(fixture.Generated))}: {code.Split('\n').Length:N0} lines, {classes.Count} entity classes, "
            + "each with a view, a column enum and a table handle:");
        foreach (var c in classes.Take(4))
        {
            n.Data(n.Dim($"public sealed partial class {c}"));
        }
        n.Data(n.Dim($"... and {classes.Count - 4} more"));
        n.Say($"{n.Dim(fixture.Show(fixture.Stamp))} records what it was generated from:");
        var stamp = File.ReadAllText(fixture.Stamp).Trim().Split(' ');
        n.Data(n.Dim($"schema SHA-256 {stamp[0][..16]}..., namespace {stamp[1]}, compiler SHA-256 {stamp[2][..16]}..."));
        var ok = classes.Count == Tables && stamp.Length == 3 && stamp[1] == "Shop.Orm";
        if (ok)
        {
            n.Good("Generated, compiled and stamped: one entity class per table.");
        }
        else
        {
            n.Bad($"expected {Tables} entity classes and a stamp for Shop.Orm; found {classes.Count} and \"{string.Join(' ', stamp)}\"");
        }
        return ok;
    }

    public bool Skip()
    {
        n.Title("Scene: skip. An unchanged schema file doesn't run the compiler");
        if (!EnsureBuilt())
        {
            return false;
        }
        var written = File.GetLastWriteTimeUtc(fixture.Generated);

        n.Step("Build again, nothing changed");
        n.Code("dotnet build Shop.csproj");
        var r = fixture.Build();
        var same = Report(r) && File.GetLastWriteTimeUtc(fixture.Generated) == written;
        n.Say(same
            ? $"The hashes match the stamp, so the compiler didn't run: {n.Dim("pim.g.cs")} was last written at {Time(written)}, as before."
            : n.Red("pim.g.cs was rewritten"));

        n.Step("Touch the schema file without changing it");
        n.Code("touch pim.cxs && dotnet build Shop.csproj");
        File.SetLastWriteTimeUtc(fixture.SchemaPath, DateTime.UtcNow.AddMinutes(1));
        r = fixture.Build();
        var touched = Report(r) && File.GetLastWriteTimeUtc(fixture.Generated) == written;
        n.Say(touched
            ? "Still skipped: the stamp holds content hashes, not times, so a checkout or a touch never reruns the compiler."
            : n.Red("pim.g.cs was rewritten"));

        n.Step("Change one doc comment");
        n.Code($"- {Doc}");
        n.Code($"+ {NewDoc}");
        fixture.WriteSchema(fixture.OriginalSchema.Replace(Doc, NewDoc));
        r = fixture.Build();
        var code = File.ReadAllText(fixture.Generated);
        var changed = Report(r) && File.GetLastWriteTimeUtc(fixture.Generated) != written && code.Contains("sold by the each");
        n.Say(changed
            ? $"The schema hash changed, so the compiler ran again; {n.Dim("pim.g.cs")} carries the new comment:"
            : n.Red("pim.g.cs was not regenerated"));
        if (changed)
        {
            n.Data(n.Dim(code.Split('\n').First(l => l.Contains("sold by the each")).Trim()));
        }
        fixture.WriteSchema(fixture.OriginalSchema);

        var ok = same && touched && changed;
        if (ok)
        {
            n.Good("Skipped twice, regenerated once.");
        }
        else
        {
            n.Bad("the target didn't skip and regenerate as expected");
        }
        return ok;
    }

    public bool Error()
    {
        n.Title("Scene: error. A bad query fails the build, located in the schema file");
        if (!EnsureBuilt())
        {
            return false;
        }

        n.Step("Add a declared query with a misspelled column");
        var bad = fixture.OriginalSchema + "\n/// One item by SKU.\n" + BadQuery + "\n";
        var line = bad.Split('\n').Length - 1;
        n.Code($"{line}: {BadQuery}");
        fixture.WriteSchema(bad);
        n.Code("dotnet build Shop.csproj");
        var r = fixture.Build();
        foreach (var e in r.Errors)
        {
            n.Data(n.Red(e));
        }
        var located = r.Exit != 0
            && r.Errors.Count == 1
            && r.Errors[0].StartsWith($"pim.cxs({line},", StringComparison.Ordinal)
            && r.Errors[0].Contains("error ORM-query-bind: CQ-")
            && !File.Exists(fixture.Stamp)
            && !r.Output.Contains("Shop -> ", StringComparison.Ordinal);
        n.Say(located
            ? $"One error, in MSBuild's canonical form: file, line and column, code, message. The build stopped before the C# compiler, and no stamp was left."
            : n.Red($"expected one located ORM-query-bind error; exit {r.Exit}"));
        if (!located)
        {
            n.Data(r.Output);
        }

        n.Step("Fix the column");
        n.Code($"{line}: {GoodQuery}");
        fixture.WriteSchema(bad.Replace(BadQuery, GoodQuery));
        r = fixture.Build();
        var code = File.Exists(fixture.Generated) ? File.ReadAllText(fixture.Generated) : "";
        var fixedOk = Report(r) && code.Contains("ItemBySkuAsync(") && File.Exists(fixture.Stamp);
        if (fixedOk)
        {
            n.Say($"The build passes, and the query is now a typed method in {n.Dim("pim.g.cs")}:");
            n.Data(n.Dim("PimQueries.ItemBySkuAsync(IOrmExecutor exec, string sku, CancellationToken ct = default)"));
        }
        fixture.WriteSchema(fixture.OriginalSchema);

        var ok = located && fixedOk;
        if (ok)
        {
            n.Good("Refused where the mistake is, then built once fixed.");
        }
        else
        {
            n.Bad("the bad query wasn't refused and fixed as expected");
        }
        return ok;
    }

    /// <summary>The skip and error scenes start from a built fixture.</summary>
    private bool EnsureBuilt()
    {
        if (fixture.Built)
        {
            return true;
        }
        n.Say(n.Dim("(building the fixture first)"));
        var r = fixture.Build();
        if (r.Exit != 0)
        {
            n.Bad($"the first build failed:\n{r.Output}");
            return false;
        }
        return true;
    }

    private bool Report(BuildResult r)
    {
        if (r.Exit == 0)
        {
            n.Data(n.Dim($"Build succeeded in {r.Seconds}."));
            return true;
        }
        n.Bad($"the build failed (exit {r.Exit}):");
        n.Data(r.Output);
        return false;
    }

    private static string Time(DateTime utc) => utc.ToLocalTime().ToString("HH:mm:ss.fff", CultureInfo.InvariantCulture);

    [GeneratedRegex(@"^public sealed partial class (\w+)", RegexOptions.Multiline)]
    private static partial Regex ClassLine();

    [GeneratedRegex(@"^table ", RegexOptions.Multiline)]
    private static partial Regex TableLine();
}
