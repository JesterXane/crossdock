namespace Crossdock.Orm.Demo.Tests;

// ORM 6's demo, every scene, without pauses or colors (JAM-963 decision 19). The demo and its build scenes need Rust.
[Trait("Toolchain", "Rust")]
public sealed class DemoTests
{
    [Fact]
    public void Every_scene_behaves_and_says_so()
    {
        var output = new StringWriter();
        Assert.True(DemoRunner.Run("all", new Narrator(output, color: false, pace: 0)), output.ToString());

        var text = output.ToString().ReplaceLineEndings("\n");
        Assert.Contains("OK  Generated, compiled and stamped: one entity class per table.", text);
        Assert.Contains("OK  Skipped twice, regenerated once.", text);
        Assert.Contains("OK  Refused where the mistake is, then built once fixed.", text);
        Assert.Contains("OK  Entities tracked their changes, views read in place, and every call was typed.", text);
        Assert.Matches(@"pim\.cxs\(\d+,\d+\): error ORM-query-bind: CQ-PIPE-0002: the step.s input has no column skew", text);
        Assert.Contains("-> Changed() [Name, DiscontinuedOn]", text);
        Assert.Contains("params [Text SKU-2, Date 2026-01-01]", text);
        Assert.DoesNotContain("FAIL", text);
        Assert.DoesNotContain("\e[", text, StringComparison.Ordinal);
    }

    [Fact]
    public void The_run_scene_alone_needs_no_build()
    {
        var output = new StringWriter();
        Assert.True(DemoRunner.Run("run", new Narrator(output, color: false, pace: 0)), output.ToString());
        Assert.DoesNotContain("dotnet build", output.ToString());
    }
}
