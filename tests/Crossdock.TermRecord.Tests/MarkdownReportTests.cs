using Crossdock.TermRecord.Rendering;

namespace Crossdock.TermRecord.Tests;

public class MarkdownReportTests
{
    // The layout of BenchmarkDotNet's *-report-github.md: the environment in a fence, then a table whose cells are
    // padded for the raw text, ** markers included.
    private const string BenchmarkReport = """
        ```

        BenchmarkDotNet v0.15.8, Windows 11
        .NET SDK 10.0.404

        Job=ShortRun  Toolchain=InProcessEmitToolchain

        ```
        | Method            | BatchSize | Mean     | Records/s |
        |------------------ |---------- |---------:|----------:|
        | **Append100kRecords** | **1**         | **20.20 ms** | **4,949,907** |
        | **Append100kRecords** | **10**        | **11.64 ms** | **8,594,511** |
        """;

    // The append latency report: the same layout, sharing the first environment lines.
    private const string LatencyReport = """
        ```

        BenchmarkDotNet v0.15.8, Windows 11
        .NET SDK 10.0.404
        Every append timed with the high-resolution clock after a warm-up; times in microseconds.

        ```
        | Fsync | Batch size | p50 (us) |
        | -- | --: | :-: |
        | OS | 1 | 0.1 |
        | before ack | 100 | 1,593.2 |
        """;

    private static string[] Plain(string text) =>
        System.Text.RegularExpressions.Regex.Replace(text, "\e\\[[0-9;]*m", "").Split('\n');

    [Theory]
    [InlineData("results/Crossdock.Messaging.Benchmarks.AppendBenchmarks-report-github.md", "AppendBenchmarks")]
    [InlineData("Crossdock.Messaging.Benchmarks.AppendLatency-report-github.md", "AppendLatency")]
    [InlineData("notes.md", "notes")]
    public void A_report_is_named_after_its_benchmark_class(string path, string name)
    {
        Assert.Equal(name, MarkdownReport.NameOf(path));
    }

    [Fact]
    public void Tables_lose_their_emphasis_markers_and_are_aligned_as_their_separator_row_says()
    {
        var lines = Plain(MarkdownReport.ToTerminalText([("AppendBenchmarks", BenchmarkReport)]));

        Assert.Equal(
        [
            "AppendBenchmarks",
            "BenchmarkDotNet v0.15.8, Windows 11",
            ".NET SDK 10.0.404",
            "Job=ShortRun  Toolchain=InProcessEmitToolchain",
            "| Method            | BatchSize |     Mean | Records/s |",
            "|-------------------|-----------|---------:|----------:|",
            "| Append100kRecords | 1         | 20.20 ms | 4,949,907 |",
            "| Append100kRecords | 10        | 11.64 ms | 8,594,511 |",
        ], lines);
    }

    [Fact]
    public void Environment_lines_shared_with_an_earlier_report_appear_once_and_centered_columns_are_centered()
    {
        var lines = Plain(MarkdownReport.ToTerminalText([("AppendBenchmarks", BenchmarkReport), ("AppendLatency", LatencyReport)]));

        Assert.Single(lines, l => l == "BenchmarkDotNet v0.15.8, Windows 11");
        var latency = lines.SkipWhile(l => l != "AppendLatency").ToArray();
        Assert.Equal(
        [
            "AppendLatency",
            "Every append timed with the high-resolution clock after a warm-up; times in microseconds.",
            "| Fsync      | Batch size | p50 (us) |",
            "|------------|-----------:|:--------:|",
            "| OS         |          1 |   0.1    |",
            "| before ack |        100 | 1,593.2  |",
        ], latency);
        Assert.Equal("", lines[lines.Length - latency.Length - 1]);
    }

    [Fact]
    public void Headings_and_the_table_header_are_bold_and_the_environment_is_dim()
    {
        var text = MarkdownReport.ToTerminalText([("R", "# Results\n| A | B |\n|---|--:|\n| x | 1 |\n```\nenv\n```")]);

        Assert.Contains("\e[1;36mR\e[0m", text);
        Assert.Contains("\e[1mResults\e[0m", text);
        Assert.Contains("\e[1m| A | B |\e[0m", text);
        Assert.Contains("\e[2menv\e[0m", text);
        Assert.Contains("\n| x | 1 |", text);
    }

    [Fact]
    public async Task Render_markdown_draws_the_reports_as_one_still_picture()
    {
        var directory = Directory.CreateTempSubdirectory("termrecord-md-");
        try
        {
            var report = Path.Combine(directory.FullName, "Crossdock.Messaging.Benchmarks.AppendLatency-report-github.md");
            await File.WriteAllTextAsync(report, LatencyReport);
            var output = new StringWriter();
            var error = new StringWriter();

            var exitCode = await Cli.RunAsync(["render", "--out", Path.Combine(directory.FullName, "bench"), "--title", "b", "--markdown", report],
                output, error);

            Assert.Equal(0, exitCode);
            Assert.Equal("", error.ToString());
            var svg = await File.ReadAllTextAsync(Path.Combine(directory.FullName, "bench.svg"));
            Assert.Contains("AppendLatency", svg);
            Assert.Contains("before ack", svg);
            Assert.DoesNotContain("```", svg);
            Assert.True(new FileInfo(Path.Combine(directory.FullName, "bench.png")).Length > 0);
        }
        finally
        {
            directory.Delete(recursive: true);
        }
    }
}
