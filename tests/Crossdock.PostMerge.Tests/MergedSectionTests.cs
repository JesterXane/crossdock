namespace Crossdock.PostMerge.Tests;

public class MergedSectionTests
{
    internal static readonly MergeContext Merge = new(
        "JAM-46", 2, "https://github.com/JesterXane/crossdock/pull/2", "0123456789abcdef", "JesterXane",
        DateTimeOffset.Parse("2026-12-05T19:00:00Z"), "https://github.com/JesterXane/crossdock");

    private const string Document = "# Proof of done: JAM-46\n\n- **Issue:** x\n\n## Summary\n\nText.\n\n## Steps\n\nMore.\n";

    [Fact]
    public void Inserts_before_the_first_section()
    {
        var result = MergedSection.Upsert(Document, Merge);

        Assert.True(result.IndexOf("## Merged") < result.IndexOf("## Summary"));
        Assert.Contains("`0123456789abcdef`", result);
        Assert.Contains("2026-12-05 19:00:00 UTC", result);
    }

    [Fact]
    public void Upsert_twice_gives_the_same_document()
    {
        var once = MergedSection.Upsert(Document, Merge);

        Assert.Equal(once, MergedSection.Upsert(once, Merge));
    }

    [Fact]
    public void Replaces_an_existing_section_without_touching_others()
    {
        var withOld = MergedSection.Upsert(Document, Merge with { MergeSha = "oldoldoldoldold0" });

        var result = MergedSection.Upsert(withOld, Merge);

        Assert.DoesNotContain("oldoldold", result);
        Assert.Single(result.Split('\n'), l => l == "## Merged");
        Assert.Contains("## Summary\n\nText.", result);
        Assert.Contains("## Steps\n\nMore.", result);
    }

    [Fact]
    public void Appends_when_there_are_no_sections()
    {
        var result = MergedSection.Upsert("# Title\n\nOnly text.", Merge);

        Assert.StartsWith("# Title\n\nOnly text.\n\n## Merged", result);
    }
}
