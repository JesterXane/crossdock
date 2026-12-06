using System.Text;

namespace Crossdock.TermRecord.Rendering;

/// <summary>
/// Turns benchmark reports in GitHub Markdown (BenchmarkDotNet's <c>*-report-github.md</c>, and the append latency
/// report written in the same layout) into terminal text for a still picture.
/// </summary>
/// <remarks>
/// Each report gets a heading from its file name (<c>Crossdock.Messaging.Benchmarks.AppendBenchmarks-report-github.md</c>
/// becomes "AppendBenchmarks"). Lines in fenced code blocks (the environment: BenchmarkDotNet version, OS, CPU, runtime,
/// job) are drawn dim, and a line already drawn for an earlier report is left out, so the shared environment appears
/// once. Tables lose their <c>**</c> emphasis markers (BenchmarkDotNet uses them to tell parameter groups apart on
/// GitHub) and are re-aligned, each column as its separator row says (<c>--:</c> right, <c>:-:</c> centered, otherwise
/// left); the header row is drawn bold. Markdown headings are drawn bold.
/// Other lines are kept as they are.
/// </remarks>
internal static class MarkdownReport
{
    private const string Bold = "\e[1m";
    private const string Dim = "\e[2m";
    private const string Heading = "\e[1;36m";
    private const string Reset = "\e[0m";

    private enum Alignment
    {
        Left,
        Right,
        Center,
    }

    /// <summary>The heading for a report file: the last dot-separated part of its name, without "-report-github.md".</summary>
    public static string NameOf(string path)
    {
        var name = Path.GetFileName(path);
        foreach (var suffix in (string[])["-report-github.md", ".md"])
        {
            if (name.EndsWith(suffix, StringComparison.OrdinalIgnoreCase))
            {
                name = name[..^suffix.Length];
                break;
            }
        }

        var dot = name.LastIndexOf('.');
        return dot >= 0 && dot < name.Length - 1 ? name[(dot + 1)..] : name;
    }

    /// <summary>The reports, in order, as one text with escape sequences.</summary>
    public static string ToTerminalText(IEnumerable<(string Name, string Markdown)> reports)
    {
        var output = new StringBuilder();
        var seen = new HashSet<string>(StringComparer.Ordinal);
        foreach (var (name, markdown) in reports)
        {
            if (output.Length > 0)
                output.Append('\n');
            output.Append(Heading).Append(name).Append(Reset).Append('\n');

            var lines = markdown.Replace("\r\n", "\n", StringComparison.Ordinal).Split('\n');
            var fenced = false;
            for (var i = 0; i < lines.Length; i++)
            {
                var line = lines[i].TrimEnd();
                if (line.StartsWith("```", StringComparison.Ordinal))
                {
                    fenced = !fenced;
                    continue;
                }

                if (fenced)
                {
                    if (line.Length > 0 && seen.Add(line))
                        output.Append(Dim).Append(line).Append(Reset).Append('\n');
                    continue;
                }

                if (line.StartsWith('|'))
                {
                    var start = i;
                    while (i + 1 < lines.Length && lines[i + 1].TrimStart().StartsWith('|'))
                        i++;
                    AppendTable(output, lines[start..(i + 1)]);
                    continue;
                }

                if (line.StartsWith('#'))
                {
                    output.Append(Bold).Append(line.TrimStart('#').Trim()).Append(Reset).Append('\n');
                    continue;
                }

                if (line.Length > 0)
                    output.Append(line).Append('\n');
            }
        }

        return output.ToString().TrimEnd('\n');
    }

    private static void AppendTable(StringBuilder output, string[] lines)
    {
        var rows = lines.Select(Cells).ToList();
        var separator = rows.FindIndex(r => r.Count > 0 && r.All(IsSeparatorCell));
        var alignments = separator >= 0
            ? rows[separator].Select(c => c.EndsWith(':') ? c.StartsWith(':') ? Alignment.Center : Alignment.Right : Alignment.Left).ToList()
            : [];
        var columns = rows.Max(r => r.Count);
        var widths = new int[columns];
        for (var r = 0; r < rows.Count; r++)
        {
            if (r == separator)
                continue;
            for (var c = 0; c < rows[r].Count; c++)
                widths[c] = Math.Max(widths[c], rows[r][c].Length);
        }

        for (var r = 0; r < rows.Count; r++)
        {
            var line = new StringBuilder("|");
            for (var c = 0; c < columns; c++)
            {
                var alignment = c < alignments.Count ? alignments[c] : Alignment.Left;
                if (r == separator)
                {
                    line.Append(alignment == Alignment.Center ? ':' : '-')
                        .Append('-', widths[c])
                        .Append(alignment == Alignment.Left ? '-' : ':')
                        .Append('|');
                    continue;
                }

                var text = c < rows[r].Count ? rows[r][c] : "";
                var padding = widths[c] - text.Length;
                var left = alignment switch
                {
                    Alignment.Right => padding,
                    Alignment.Center => padding / 2,
                    _ => 0,
                };
                line.Append(' ').Append(' ', left).Append(text).Append(' ', padding - left).Append(" |");
            }

            var bold = r < separator || (separator < 0 && r == 0);
            output.Append(bold ? Bold + line + Reset : line.ToString()).Append('\n');
        }
    }

    private static bool IsSeparatorCell(string cell) =>
        cell.Length > 0 && cell.All(ch => ch is '-' or ':') && cell.Contains('-', StringComparison.Ordinal);

    private static List<string> Cells(string line)
    {
        var trimmed = line.Trim();
        if (trimmed.StartsWith('|'))
            trimmed = trimmed[1..];
        if (trimmed.EndsWith('|'))
            trimmed = trimmed[..^1];
        return trimmed.Split('|').Select(c => c.Replace("**", "", StringComparison.Ordinal).Trim()).ToList();
    }
}
