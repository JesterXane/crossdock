using System.Globalization;
using System.Text;
using Crossdock.TermRecord.Recording;
using Crossdock.TermRecord.Terminal;

namespace Crossdock.TermRecord.Rendering;

/// <summary>
/// Draws a recording as SVG: a terminal window whose text stays text (no glyphs are drawn, so it stays sharp and
/// selectable). More than one frame makes an animation that plays by itself where an SVG is shown as an image, as GitHub
/// shows one in Markdown: CSS keyframes only, no script.
/// </summary>
/// <remarks>
/// Every distinct screen line is defined once and each frame places the lines it shows with &lt;use&gt;, so a long
/// recording stays small. The frames sit side by side on a strip; one keyframe per frame moves the strip so that frame is
/// in view, with step timing so frames switch instead of sliding. Each text run has a textLength of its cells, so columns
/// line up whatever monospace font the viewer has.
/// </remarks>
internal sealed class SvgRenderer(Theme theme)
{
    public const double FontSize = 14;
    public const double CellWidth = FontSize * 0.6;
    public const double LineHeight = 19;
    public const double Padding = 16;
    public const double TitleBarHeight = 34;
    public const double FrameGap = 64;

    private const string FontFamily = "ui-monospace, SFMono-Regular, 'SF Mono', Menlo, Consolas, 'Liberation Mono', 'DejaVu Sans Mono', monospace";

    public string Render(TerminalRecording recording)
    {
        var termWidth = recording.Columns * CellWidth;
        var stride = termWidth + FrameGap; // frames sit apart on the strip, so no edge of a neighbor shows
        var termHeight = recording.Rows * LineHeight;
        var width = termWidth + 2 * Padding;
        var height = TitleBarHeight + termHeight + 2 * Padding;
        var animated = recording.Frames.Count > 1;

        var lineIds = new Dictionary<ScreenLine, string>();
        foreach (var frame in recording.Frames)
        {
            foreach (var line in frame.Screen.Lines)
            {
                if (!IsBlank(line) && !lineIds.ContainsKey(line))
                    lineIds[line] = Id(lineIds.Count);
            }
        }

        var svg = new StringBuilder();
        svg.Append(CultureInfo.InvariantCulture,
            $"<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{N(width)}\" height=\"{N(height)}\" viewBox=\"0 0 {N(width)} {N(height)}\" role=\"img\" aria-label=\"{Escape(recording.Title)}\" xml:space=\"preserve\">\n");
        svg.Append($"<title>{Escape(recording.Title)}</title>\n");
        svg.Append($"<desc>{Escape(recording.LastScreen.PlainText.TrimEnd())}</desc>\n");
        svg.Append("<style>\n");
        svg.Append($"text{{font-family:{FontFamily};font-size:{N(FontSize)}px;white-space:pre}}\n");
        svg.Append(".b{font-weight:bold}.i{font-style:italic}.u{text-decoration:underline}.s{text-decoration:line-through}.us{text-decoration:underline line-through}\n");
        if (animated)
        {
            svg.Append(CultureInfo.InvariantCulture, $".strip{{animation:play {recording.DurationMs}ms step-end infinite}}\n");
            svg.Append("@keyframes play{");
            for (var i = 0; i < recording.Frames.Count; i++)
            {
                var percent = 100.0 * recording.Frames[i].StartMs / recording.DurationMs;
                svg.Append(CultureInfo.InvariantCulture, $"{percent:0.####}%{{transform:translateX({N(-i * stride)}px)}}");
            }

            svg.Append(CultureInfo.InvariantCulture, $"100%{{transform:translateX({N(-(recording.Frames.Count - 1) * stride)}px)}}}}\n");
        }

        svg.Append("</style>\n");

        // The window.
        svg.Append($"<rect x=\"0.5\" y=\"0.5\" width=\"{N(width - 1)}\" height=\"{N(height - 1)}\" rx=\"8\" fill=\"{theme.Background.Hex}\" stroke=\"{theme.Border.Hex}\"/>\n");
        svg.Append($"<path d=\"M0.5 {N(TitleBarHeight)}V8.5a8 8 0 0 1 8-8H{N(width - 8.5)}a8 8 0 0 1 8 8V{N(TitleBarHeight)}Z\" fill=\"{theme.Chrome.Hex}\" stroke=\"{theme.Border.Hex}\"/>\n");
        var dotY = TitleBarHeight / 2;
        svg.Append($"<circle cx=\"20\" cy=\"{N(dotY)}\" r=\"6\" fill=\"#ff5f57\"/><circle cx=\"40\" cy=\"{N(dotY)}\" r=\"6\" fill=\"#febc2e\"/><circle cx=\"60\" cy=\"{N(dotY)}\" r=\"6\" fill=\"#28c840\"/>\n");
        svg.Append($"<text x=\"{N(width / 2)}\" y=\"{N(dotY + 4.5)}\" text-anchor=\"middle\" fill=\"{theme.ChromeText.Hex}\">{Escape(recording.Title)}</text>\n");

        // The terminal: a nested viewport that clips the strip of frames.
        svg.Append($"<svg x=\"{N(Padding)}\" y=\"{N(TitleBarHeight + Padding)}\" width=\"{N(termWidth)}\" height=\"{N(termHeight)}\" overflow=\"hidden\">\n");
        svg.Append("<defs>\n");
        foreach (var (line, id) in lineIds)
            svg.Append($"<g id=\"{id}\">{RenderLine(line)}</g>\n");
        svg.Append("</defs>\n");
        svg.Append(animated ? "<g class=\"strip\">\n" : "<g>\n");
        for (var i = 0; i < recording.Frames.Count; i++)
        {
            var screen = recording.Frames[i].Screen;
            svg.Append(animated ? $"<g transform=\"translate({N(i * stride)} 0)\">" : "<g>");
            for (var row = 0; row < screen.Lines.Count; row++)
            {
                if (lineIds.TryGetValue(screen.Lines[row], out var id))
                    svg.Append($"<use href=\"#{id}\" y=\"{N(row * LineHeight)}\"/>");
            }

            if (animated && screen.CursorVisible)
            {
                svg.Append($"<rect x=\"{N(screen.CursorColumn * CellWidth)}\" y=\"{N(screen.CursorRow * LineHeight)}\" width=\"{N(CellWidth)}\" height=\"{N(LineHeight)}\" fill=\"{theme.Foreground.Hex}\" opacity=\"0.6\"/>");
            }

            svg.Append("</g>\n");
        }

        svg.Append("</g>\n</svg>\n</svg>\n");
        return svg.ToString();
    }

    private string RenderLine(ScreenLine line)
    {
        var output = new StringBuilder();
        var column = 0;
        foreach (var run in line.Runs)
        {
            var length = run.Text.EnumerateRunes().Count();
            var (foreground, background, defaultBackground) = theme.Resolve(run.Style);
            if (!defaultBackground)
                output.Append($"<rect x=\"{N(column * CellWidth)}\" width=\"{N(length * CellWidth)}\" height=\"{N(LineHeight)}\" fill=\"{background.Hex}\"/>");

            var runes = run.Text.EnumerateRunes().ToArray();
            var first = Array.FindIndex(runes, r => r.Value != ' ');
            if (first >= 0)
            {
                var last = Array.FindLastIndex(runes, r => r.Value != ' ');
                var text = string.Concat(runes[first..(last + 1)].Select(r => r.ToString()));
                var cells = last - first + 1;
                var classes = Classes(run.Style.Attributes);
                output.Append(CultureInfo.InvariantCulture,
                    $"<text x=\"{N((column + first) * CellWidth)}\" y=\"{N(Baseline)}\" textLength=\"{N(cells * CellWidth)}\" lengthAdjust=\"spacing\" fill=\"{foreground.Hex}\"{classes}>{Escape(text)}</text>");
            }

            column += length;
        }

        return output.ToString();
    }

    private static double Baseline => (LineHeight + FontSize * 0.7) / 2;

    private static string Classes(TextAttributes attributes)
    {
        var classes = new List<string>();
        if (attributes.HasFlag(TextAttributes.Bold))
            classes.Add("b");
        if (attributes.HasFlag(TextAttributes.Italic))
            classes.Add("i");
        var underline = attributes.HasFlag(TextAttributes.Underline);
        var strike = attributes.HasFlag(TextAttributes.Strikethrough);
        if (underline && strike)
            classes.Add("us");
        else if (underline)
            classes.Add("u");
        else if (strike)
            classes.Add("s");
        return classes.Count == 0 ? "" : $" class=\"{string.Join(' ', classes)}\"";
    }

    private bool IsBlank(ScreenLine line) =>
        line.Runs.All(r => theme.Resolve(r.Style).DefaultBackground && r.Text.All(c => c == ' '));

    /// <summary>Short ids: a, b, ..., z, ba, bb, ...</summary>
    private static string Id(int n)
    {
        var id = new StringBuilder();
        do
        {
            id.Insert(0, (char)('a' + n % 26));
            n /= 26;
        }
        while (n > 0);
        return id.ToString();
    }

    private static string N(double value) => value.ToString("0.##", CultureInfo.InvariantCulture);

    /// <summary>Text safe inside XML: markup characters escaped, characters XML does not allow replaced.</summary>
    internal static string Escape(string text)
    {
        var output = new StringBuilder(text.Length);
        foreach (var rune in text.EnumerateRunes())
        {
            switch (rune.Value)
            {
                case '&':
                    output.Append("&amp;");
                    break;
                case '<':
                    output.Append("&lt;");
                    break;
                case '>':
                    output.Append("&gt;");
                    break;
                case '"':
                    output.Append("&quot;");
                    break;
                case '\n' or '\t':
                    output.Append((char)rune.Value);
                    break;
                case < 0x20 or 0xFFFE or 0xFFFF:
                    output.Append('�');
                    break;
                default:
                    output.Append(rune.ToString());
                    break;
            }
        }

        return output.ToString();
    }
}
