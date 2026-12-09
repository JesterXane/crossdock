using System.Buffers.Binary;
using System.Xml.Linq;
using Crossdock.TermRecord.Rendering;

namespace Crossdock.TermRecord.Tests;

/// <summary>The <c>chart csv</c> command's bar chart (JAM-942): CSV parsing, colors by group, axis steps and both outputs.</summary>
public class BarChartTests
{
    private static readonly XNamespace Svg = "http://www.w3.org/2000/svg";

    private const string Csv = """
        panel,label,group,value,low,high
        first panel,ours <a&b>,candidate,120.5,110,130
        first panel,rival,rival,80,75,85.5
        second panel,limit,limit,300,290,310
        first panel,proven,proven,100,100,100
        """;

    private static BarChart Chart() =>
        new(Theme.Dark, BarChart.ParseCsv(Csv), ["candidate", "rival", "proven"], ["limit"], "M lookups/s");

    [Fact]
    public void Panels_and_bars_keep_their_file_order()
    {
        var panels = BarChart.ParseCsv(Csv);

        Assert.Equal(["first panel", "second panel"], panels.Select(p => p.Title));
        Assert.Equal(["ours <a&b>", "rival", "proven"], panels[0].Bars.Select(b => b.Label));
        Assert.Equal(new Bar("rival", "rival", 80, 75, 85.5), panels[0].Bars[1]);
    }

    [Theory]
    [InlineData("panel,label\n", "header")]
    [InlineData("panel,label,group,value,low,high\np,l,g,1,2\n", "6 fields")]
    [InlineData("panel,label,group,value,low,high\np,l,g,x,0,2\n", "not a finite number")]
    [InlineData("panel,label,group,value,low,high\np,l,g,-1,-2,0\n", "not a finite number")]
    [InlineData("panel,label,group,value,low,high\np,l,g,5,6,7\n", "low <= value <= high")]
    public void Bad_csv_is_rejected_with_its_reason(string csv, string reason)
    {
        var e = Assert.Throws<ArgumentException>(() => BarChart.ParseCsv(csv));
        Assert.Contains(reason, e.Message);
    }

    [Fact]
    public void Every_group_needs_a_color_and_at_most_three_are_categorical()
    {
        var panels = BarChart.ParseCsv(Csv);
        Assert.Contains("\"limit\"", Assert.Throws<ArgumentException>(() =>
            new BarChart(Theme.Dark, panels, ["candidate", "rival", "proven"], [], "u")).Message);
        Assert.Throws<ArgumentException>(() =>
            new BarChart(Theme.Dark, panels, ["candidate", "rival", "proven", "x"], ["limit"], "u"));
    }

    [Theory]
    [InlineData(4300, 1000)]
    [InlineData(1000, 200)]
    [InlineData(9.5, 2)]
    [InlineData(0.07, 0.02)]
    [InlineData(0, 1)]
    public void Axis_steps_are_one_two_or_five_times_a_power_of_ten(double max, double step) =>
        Assert.Equal(step, BarChart.NiceStep(max), 9);

    [Fact]
    public void The_svg_colors_each_bar_by_its_group_and_carries_a_tooltip()
    {
        var document = XDocument.Parse(Chart().RenderSvg("chart <title>"));
        var bars = document.Descendants(Svg + "g").ToList();

        Assert.Equal(4, bars.Count);
        var fills = bars.Select(g => (string?)g.Element(Svg + "path")!.Attribute("fill")).ToList();
        Assert.Equal(
            [BarChart.Categorical[0].Hex, BarChart.Categorical[1].Hex, BarChart.Categorical[2].Hex, Theme.Dark.ChromeText.Hex],
            fills);
        Assert.Equal("ours <a&b>: 120.5 [110.0, 130.0] M lookups/s (99% CI)", bars[0].Element(Svg + "title")!.Value);
        Assert.Contains(document.Descendants(Svg + "text"), t => t.Value == "ours <a&b>");
        Assert.Equal("chart <title>", (string?)document.Root!.Attribute("aria-label"));
    }

    [Fact]
    public void The_png_is_a_valid_png_whose_size_matches_the_layout()
    {
        var png = Chart().RenderPng("t", GlyphSources.Default);

        Assert.True(png.AsSpan(0, 8).SequenceEqual(PngEncoder.Signature));
        var width = BinaryPrimitives.ReadInt32BigEndian(png.AsSpan(16, 4));
        var height = BinaryPrimitives.ReadInt32BigEndian(png.AsSpan(20, 4));
        var svg = XDocument.Parse(Chart().RenderSvg("t", GlyphSources.Default.CellWidth, GlyphSources.Default.CellHeight)).Root!;
        Assert.Equal((string?)svg.Attribute("width"), width.ToString());
        Assert.Equal((string?)svg.Attribute("height"), height.ToString());
    }

    [Fact]
    public async Task The_chart_command_writes_both_files_and_reports_usage_errors()
    {
        var dir = Directory.CreateTempSubdirectory("termrecord-chart-");
        try
        {
            var csv = Path.Combine(dir.FullName, "in.csv");
            await File.WriteAllTextAsync(csv, Csv);
            var outPath = Path.Combine(dir.FullName, "out", "chart");
            var output = new StringWriter();
            var error = new StringWriter();

            var code = await Cli.RunAsync(
                ["chart", "csv", "--out", outPath, "--csv", csv, "--unit", "u", "--group", "candidate", "--group", "rival", "--group", "proven", "--neutral", "limit"],
                output, error);

            Assert.Equal(0, code);
            Assert.True(File.Exists(outPath + ".svg"));
            Assert.True(File.Exists(outPath + ".png"));
            Assert.Equal(2, await Cli.RunAsync(["chart", "csv", "--out", outPath, "--csv", csv], output, error));
            Assert.Contains("--unit", error.ToString());
            Assert.Equal(2, await Cli.RunAsync(["chart", "csv", "--bogus"], output, error));

            var usage = new StringWriter();
            Assert.Equal(2, await Cli.RunAsync(["chart"], output, usage));
            Assert.Contains("chart history", usage.ToString());
            Assert.Contains("chart bars", usage.ToString());
            Assert.Contains("chart csv", usage.ToString());
        }
        finally
        {
            dir.Delete(recursive: true);
        }
    }
}
