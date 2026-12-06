namespace Crossdock.PostMerge.Tests;

/// <summary>
/// The bug behind the 404 images in the Linear proof documents of JAM-157 and JAM-158: the proof's media links are relative to
/// docs/proof/, and were copied to Linear as they were.
/// </summary>
public class ProofLinksTests
{
    private static readonly MergeContext Merge = MergedSectionTests.Merge;
    private const string Raw = "https://github.com/JesterXane/crossdock/raw/0123456789abcdef/docs/proof/";

    [Fact]
    public void An_embedded_svg_becomes_the_absolute_url_of_its_png_sibling()
    {
        var result = ProofLinks.Absolutize("![Tests](media/JAM-158/tests.svg)", Merge, path => path == "docs/proof/media/JAM-158/tests.png");

        Assert.Equal($"![Tests]({Raw}media/JAM-158/tests.png)", result);
    }

    [Fact]
    public void An_svg_without_a_png_sibling_keeps_its_extension()
    {
        var result = ProofLinks.Absolutize("![Diagram](media/JAM-158/diagram.svg)", Merge, _ => false);

        Assert.Equal($"![Diagram]({Raw}media/JAM-158/diagram.svg)", result);
    }

    [Fact]
    public void Other_relative_links_point_at_the_file_on_GitHub_and_dot_segments_resolve()
    {
        var result = ProofLinks.Absolutize("See [JAM-157](./JAM-157.md) and [CLAUDE.md](../../CLAUDE.md \"rules\").", Merge, _ => false);

        Assert.Equal(
            "See [JAM-157](https://github.com/JesterXane/crossdock/blob/0123456789abcdef/docs/proof/JAM-157.md) and " +
            "[CLAUDE.md](https://github.com/JesterXane/crossdock/blob/0123456789abcdef/CLAUDE.md \"rules\").",
            result);
    }

    [Fact]
    public void Absolute_urls_anchors_and_site_paths_are_left_alone_so_a_second_pass_changes_nothing()
    {
        const string text = "![a](https://uploads.linear.app/x.png) [b](#summary) [c](/wiki) [d](mailto:x@example.com)";
        Assert.Equal(text, ProofLinks.Absolutize(text, Merge, _ => true));

        var once = ProofLinks.Absolutize("![Tests](media/JAM-158/tests.svg)", Merge, _ => true);
        Assert.Equal(once, ProofLinks.Absolutize(once, Merge, _ => true));
    }
}
