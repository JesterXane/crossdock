using System.Buffers.Binary;
using Crossdock.TermRecord.Charts;

namespace Crossdock.TermRecord.Tests;

/// <summary>The <c>chart values</c> command (JAM-954, proof decision D2).</summary>
public class ValuesChartTests
{
    private const string Input = "# peak version-store bytes\nhyper-steam\t1250000000\nin-row\t830500\n\npostgresql\t-\n";

    [Fact]
    public void The_input_is_label_tab_value_with_dash_for_not_measured_and_comments_skipped()
    {
        var values = ValuesChart.Parse(Input);
        Assert.Equal(
            [new LabelledValue("hyper-steam", 1.25e9), new LabelledValue("in-row", 830500), new LabelledValue("postgresql", null)],
            values);
        Assert.Equal(values, ValuesChart.Parse(Input.Replace("\n", "\r\n", StringComparison.Ordinal)));
    }

    [Theory]
    [InlineData("a\t-5\n", "line 1")]
    [InlineData("a\t1\nb 2\n", "line 2")]
    [InlineData("a\tNaN\n", "line 1")]
    [InlineData("\tlabel-less\n", "line 1")]
    [InlineData("# only a comment\n", "no values")]
    public void Bad_input_names_its_line(string text, string message)
    {
        var e = Assert.Throws<InvalidDataException>(() => ValuesChart.Parse(text));
        Assert.Contains(message, e.Message, StringComparison.Ordinal);
    }

    [Theory]
    [InlineData(512, "bytes", "512 B")]
    [InlineData(830500, "bytes", "830 kB")]
    [InlineData(1.25e9, "bytes", "1.25 GB")]
    [InlineData(32e9, "bytes", "32.0 GB")]
    [InlineData(17, "aborts", "17.0 aborts")]
    public void Values_print_with_three_significant_digits(double value, string unit, string expected) =>
        Assert.Equal(expected, ValuesChart.Format(value, unit));

    [Fact]
    public void Each_value_gets_a_bar_scaled_to_the_largest_and_an_unmeasured_one_gets_text()
    {
        var chart = ValuesChart.Draw(ValuesChart.Parse(Input), "bytes", "peak bytes");

        Assert.Equal("peak bytes", chart.Title);
        Assert.Equal([0x89, (byte)'P', (byte)'N', (byte)'G'], chart.Png[..4]);
        Assert.Equal((1100, 96 + 3 * 28 + 36),
            (BinaryPrimitives.ReadInt32BigEndian(chart.Png.AsSpan(16)), BinaryPrimitives.ReadInt32BigEndian(chart.Png.AsSpan(20))));
        // Two bars in the series colour: the largest spans the plot (520 to 940), the other is to scale.
        Assert.Contains("x=\"520\" y=\"83\" width=\"420\" height=\"12\" fill=\"#338ced\"", chart.Svg, StringComparison.Ordinal);
        Assert.Contains("x=\"520\" y=\"111\" width=\"0.28\" height=\"12\" fill=\"#338ced\"", chart.Svg, StringComparison.Ordinal);
        Assert.Equal(2, CountOf(chart.Svg, "fill=\"#338ced\""));
        Assert.Contains(">1.25 GB<", chart.Svg, StringComparison.Ordinal);
        Assert.Contains(">830 kB<", chart.Svg, StringComparison.Ordinal);
        Assert.Contains(">not measured<", chart.Svg, StringComparison.Ordinal);
    }

    [Fact]
    public async Task The_command_writes_both_files_and_rejects_unknown_options()
    {
        var dir = Directory.CreateTempSubdirectory("termrecord-values-");
        try
        {
            var input = Path.Combine(dir.FullName, "peak.tsv");
            await File.WriteAllTextAsync(input, Input);
            var outPath = Path.Combine(dir.FullName, "out", "peak");
            using var output = new StringWriter();
            using var error = new StringWriter();

            Assert.Equal(0, await ChartCommand.RunAsync(["values", "--in", input, "--unit", "bytes", "--out", outPath], output, error));
            Assert.True(File.Exists(outPath + ".svg"));
            Assert.True(File.Exists(outPath + ".png"));
            Assert.Contains(": peak.tsv", output.ToString(), StringComparison.Ordinal);

            Assert.Equal(2, await ChartCommand.RunAsync(["values", "--in", input, "--out", outPath], output, error));
            Assert.Contains("--unit is required", error.ToString(), StringComparison.Ordinal);
            Assert.Equal(2, await ChartCommand.RunAsync(["values", "--in", input, "--unit", "bytes", "--run", "x", "--out", outPath], output, error));
            await File.WriteAllTextAsync(input, "a\tlots\n");
            Assert.Equal(1, await ChartCommand.RunAsync(["values", "--in", input, "--unit", "bytes", "--out", outPath], output, error));
        }
        finally
        {
            dir.Delete(recursive: true);
        }
    }

    private static int CountOf(string text, string part)
    {
        var count = 0;
        for (var i = text.IndexOf(part, StringComparison.Ordinal); i >= 0; i = text.IndexOf(part, i + part.Length, StringComparison.Ordinal))
            count++;
        return count;
    }
}
