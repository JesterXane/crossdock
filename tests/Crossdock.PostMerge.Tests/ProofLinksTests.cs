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

    // The bug that damaged the Linear document "Proof of done: JAM-163" after its merge: Linear stores every link target in
    // angle brackets, [text](<url>), and the rewriter took "<https://..." for a relative path. These lines are copied from
    // that document as Linear stored it before the merge (the damaged links restored to their original URLs).
    private const string Jam163LinearExcerpt =
        "  * The broker gives each request a correlation id: a UUIDv7 ([RFC 9562](<https://www.rfc-editor.org/rfc/rfc9562>)) from the broker's clock.\n" +
        "That is the design of Kafka's KIP-480 ([KIP-480](<https://cwiki.apache.org/confluence/display/KAFKA/KIP-480%3A+Sticky+Partitioner>): \"sticking\" to a partition \"until the batch is full\").\n" +
        "* `benchmarks`**:** the three tables in [Benchmarks](<#benchmarks>), under the machine header.\n" +
        "* \\[R16\\] Background tasks with hosted services in [ASP.NET](<http://ASP.NET>) Core. [https://learn.microsoft.com/en-us/aspnet/core/fundamentals/host/hosted-services](<https://learn.microsoft.com/en-us/aspnet/core/fundamentals/host/hosted-services>)\n";

    [Fact]
    public void The_JAM_163_Linear_document_keeps_its_angle_bracket_links()
    {
        Assert.Equal(Jam163LinearExcerpt, ProofLinks.Absolutize(Jam163LinearExcerpt, Merge, _ => true));
    }

    [Fact]
    public void An_absolute_url_in_angle_brackets_is_left_alone()
    {
        const string text = "[RFC 9562](<https://www.rfc-editor.org/rfc/rfc9562>) [b](<#summary>) [c](</wiki>) [d](<mailto:x@example.com>)";
        Assert.Equal(text, ProofLinks.Absolutize(text, Merge, _ => true));
    }

    [Fact]
    public void An_absolute_inline_link_is_left_alone()
    {
        const string text = "See [RFC 9562](https://www.rfc-editor.org/rfc/rfc9562 \"UUIDs\") and [the wiki](https://github.com/JesterXane/crossdock/wiki/Data-Model#tables).";
        Assert.Equal(text, ProofLinks.Absolutize(text, Merge, _ => true));
    }

    [Fact]
    public void An_autolink_and_a_bare_url_are_left_alone()
    {
        const string text = "<https://www.rfc-editor.org/rfc/rfc9562> and https://www.rfc-editor.org/rfc/rfc9562 and (https://example.com/a)";
        Assert.Equal(text, ProofLinks.Absolutize(text, Merge, _ => true));
    }

    [Fact]
    public void An_absolute_image_is_left_alone_in_either_form()
    {
        const string text = "![a](https://uploads.linear.app/x.svg) ![b](<https://uploads.linear.app/y.svg>)";
        Assert.Equal(text, ProofLinks.Absolutize(text, Merge, _ => true));
    }

    [Fact]
    public void A_relative_target_in_angle_brackets_is_rewritten_and_keeps_its_brackets()
    {
        var result = ProofLinks.Absolutize("![Tests](<media/JAM-158/tests.svg>) [JAM-157](<./JAM-157.md>)", Merge, path => path == "docs/proof/media/JAM-158/tests.png");

        Assert.Equal(
            $"![Tests](<{Raw}media/JAM-158/tests.png>) [JAM-157](<https://github.com/JesterXane/crossdock/blob/0123456789abcdef/docs/proof/JAM-157.md>)",
            result);
        Assert.Equal(result, ProofLinks.Absolutize(result, Merge, _ => true));
    }
}
