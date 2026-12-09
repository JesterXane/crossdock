using System.Globalization;
using System.Text;

namespace Crossdock.TermRecord.Rendering;

/// <summary>One bar: its label, its group (which sets its color), its value and its confidence interval.</summary>
internal sealed record Bar(string Label, string Group, double Value, double Low, double High);

/// <summary>One panel of bars, drawn on its own axis, in file order.</summary>
internal sealed record BarPanel(string Title, IReadOnlyList<Bar> Bars);

/// <summary>
/// A horizontal bar chart with confidence-interval whiskers, drawn as an SVG and a PNG in the same window as the
/// terminal recordings (JAM-942). Input is CSV with the header <c>panel,label,group,value,low,high</c>; panels and bars
/// keep their file order.
/// <para>
/// Colors follow the group, never the rank: the categorical groups take the first slots of the dataviz reference
/// palette's dark steps in the order given (validated against this theme's surface, all pairs: blue, orange, aqua);
/// neutral groups (such as limits) take the theme's secondary text color. Each bar is labeled on the axis and its value
/// printed at its end, so identity never rests on color alone; the SVG carries a tooltip per bar.
/// </para>
/// </summary>
internal sealed class BarChart
{
    /// <summary>The dataviz reference palette's categorical slots 1 to 3, dark steps.</summary>
    public static readonly Rgb[] Categorical = [Rgb.Parse("#338ced"), Rgb.Parse("#e76624"), Rgb.Parse("#00a888")];

    private const int Padding = PngRenderer.Padding;
    private const int TitleBarHeight = PngRenderer.TitleBarHeight;
    private const int RowHeight = 24;
    private const int BarThickness = 14;
    private const int PlotWidth = 560;
    private const int Radius = 4;

    private readonly Theme _theme;
    private readonly IReadOnlyList<BarPanel> _panels;
    private readonly Dictionary<string, Rgb> _colors = new(StringComparer.Ordinal);
    private readonly IReadOnlyList<string> _legend;

    public BarChart(Theme theme, IReadOnlyList<BarPanel> panels, IReadOnlyList<string> groups, IReadOnlyList<string> neutral, string unit)
    {
        if (groups.Count > Categorical.Length)
            throw new ArgumentException($"at most {Categorical.Length} categorical groups (the palette's all-pairs cap); fold the rest into a neutral group");
        _theme = theme;
        _panels = panels;
        Unit = unit;
        for (var i = 0; i < groups.Count; i++)
            _colors[groups[i]] = Categorical[i];
        foreach (var n in neutral)
            _colors[n] = theme.ChromeText;
        foreach (var bar in panels.SelectMany(p => p.Bars))
        {
            if (!_colors.ContainsKey(bar.Group))
                throw new ArgumentException($"bar \"{bar.Label}\": group \"{bar.Group}\" is neither a --group nor a --neutral");
        }

        _legend = [.. groups, .. neutral];
    }

    public string Unit { get; }

    /// <summary>Reads the CSV: a header line, then one bar per line. Commas inside a field are not supported.</summary>
    public static IReadOnlyList<BarPanel> ParseCsv(string csv)
    {
        var lines = csv.Split('\n').Select(l => l.TrimEnd('\r')).Where(l => l.Length > 0).ToList();
        if (lines.Count == 0 || lines[0] != "panel,label,group,value,low,high")
            throw new ArgumentException("the CSV must start with the header panel,label,group,value,low,high");
        var panels = new List<(string Title, List<Bar> Bars)>();
        for (var n = 1; n < lines.Count; n++)
        {
            var f = lines[n].Split(',');
            if (f.Length != 6)
                throw new ArgumentException($"line {n + 1}: expected 6 fields, got {f.Length}");
            double Number(int i) => double.TryParse(f[i], NumberStyles.Float, CultureInfo.InvariantCulture, out var v) && double.IsFinite(v) && v >= 0
                ? v
                : throw new ArgumentException($"line {n + 1}: \"{f[i]}\" is not a finite number >= 0");
            var bar = new Bar(f[1], f[2], Number(3), Number(4), Number(5));
            if (!(bar.Low <= bar.Value && bar.Value <= bar.High))
                throw new ArgumentException($"line {n + 1}: low <= value <= high does not hold");
            var panel = panels.FindIndex(p => p.Title == f[0]);
            if (panel < 0)
            {
                panels.Add((f[0], []));
                panel = panels.Count - 1;
            }

            panels[panel].Bars.Add(bar);
        }

        return panels.Select(p => new BarPanel(p.Title, p.Bars)).ToList();
    }

    /// <summary>A "nice" axis step (1, 2 or 5 times a power of ten) giving at most about five intervals up to <paramref name="max"/>.</summary>
    public static double NiceStep(double max)
    {
        if (max <= 0)
            return 1;
        var raw = max / 5;
        var power = Math.Pow(10, Math.Floor(Math.Log10(raw)));
        foreach (var m in new[] { 1.0, 2.0, 5.0, 10.0 })
        {
            if (m * power >= raw)
                return m * power;
        }

        return 10 * power;
    }

    private sealed record Layout(int Width, int Height, int LabelX, int PlotX, int ValueX, int LegendY, IReadOnlyList<(BarPanel Panel, int Top, double AxisMax, double Step)> Panels);

    private Layout Measure(int cellWidth, int cellHeight)
    {
        var labelChars = _panels.SelectMany(p => p.Bars).Select(b => b.Label.Length).DefaultIfEmpty(0).Max();
        var valueChars = _panels.SelectMany(p => p.Bars).Select(b => ValueText(b).Length).DefaultIfEmpty(0).Max();
        var labelX = Padding;
        var plotX = labelX + (labelChars + 2) * cellWidth;
        var valueX = plotX + PlotWidth + cellWidth;
        var width = valueX + valueChars * cellWidth + Padding;
        var legendY = TitleBarHeight + Padding;
        var y = legendY + cellHeight + Padding;
        var panels = new List<(BarPanel, int, double, double)>();
        foreach (var panel in _panels)
        {
            var max = panel.Bars.Select(b => b.High).DefaultIfEmpty(0).Max();
            var step = NiceStep(max);
            var axisMax = Math.Max(step, Math.Ceiling(max / step) * step);
            panels.Add((panel, y, axisMax, step));
            // Panel title, the bars, then the tick labels and a gap.
            y += cellHeight + 4 + panel.Bars.Count * RowHeight + cellHeight + Padding;
        }

        return new Layout(width, y + Padding / 2, labelX, plotX, valueX, legendY, panels);
    }

    private string ValueText(Bar b) =>
        string.Create(CultureInfo.InvariantCulture, $"{b.Value:0.0} [{b.Low:0.0}, {b.High:0.0}]");

    private static string Tick(double v) => v.ToString("0.###", CultureInfo.InvariantCulture);

    /// <summary>The chart as a PNG, with its text drawn from <paramref name="glyphs"/>.</summary>
    public byte[] RenderPng(string title, IGlyphSource glyphs)
    {
        var cw = glyphs.CellWidth;
        var ch = glyphs.CellHeight;
        var layout = Measure(cw, ch);
        var raster = new Raster(layout.Width, layout.Height, _theme.Background);
        raster.FillRectangle(0, 0, layout.Width, TitleBarHeight, _theme.Chrome);
        raster.FillRectangle(0, TitleBarHeight, layout.Width, 1, _theme.Border);
        Outline(raster, 0, 0, layout.Width, layout.Height, _theme.Border);
        Text(raster, glyphs, (layout.Width - title.Length * cw) / 2, (TitleBarHeight - ch) / 2, title, _theme.ChromeText);

        // Legend: a swatch and the group's name, in the fixed group order.
        var x = layout.LabelX;
        foreach (var group in _legend)
        {
            raster.FillRectangle(x, layout.LegendY + (ch - 12) / 2, 12, 12, _colors[group]);
            x += 18;
            Text(raster, glyphs, x, layout.LegendY, group, _theme.Foreground);
            x += (group.Length + 3) * cw;
        }

        Text(raster, glyphs, x, layout.LegendY, $"(whiskers: 99% CI; unit: {Unit})", _theme.ChromeText);

        foreach (var (panel, top, axisMax, step) in layout.Panels)
        {
            Text(raster, glyphs, layout.LabelX, top, panel.Title, _theme.Foreground);
            var barsTop = top + ch + 4;
            var barsBottom = barsTop + panel.Bars.Count * RowHeight;
            int X(double v) => layout.PlotX + (int)Math.Round(v / axisMax * PlotWidth);

            // Recessive grid: one-pixel lines in the border color, with the tick values below.
            for (var t = 0.0; t <= axisMax + step / 2; t += step)
            {
                raster.FillRectangle(X(t), barsTop, 1, barsBottom - barsTop, _theme.Border);
                var label = Tick(t);
                Text(raster, glyphs, X(t) - label.Length * cw / 2, barsBottom + 2, label, _theme.ChromeText);
            }

            for (var i = 0; i < panel.Bars.Count; i++)
            {
                var bar = panel.Bars[i];
                var rowY = barsTop + i * RowHeight;
                var barY = rowY + (RowHeight - BarThickness) / 2;
                Text(raster, glyphs, layout.PlotX - (bar.Label.Length + 1) * cw, rowY + (RowHeight - ch) / 2, bar.Label, _theme.Foreground);
                RoundedEndBar(raster, layout.PlotX, barY, Math.Max(1, X(bar.Value) - layout.PlotX), BarThickness, _colors[bar.Group]);

                // The whisker: a 2 px line from low to high with 2 px caps, in the text color.
                var mid = barY + BarThickness / 2 - 1;
                raster.FillRectangle(X(bar.Low), mid, Math.Max(2, X(bar.High) - X(bar.Low)), 2, _theme.Foreground);
                raster.FillRectangle(X(bar.Low), barY + 1, 2, BarThickness - 2, _theme.Foreground);
                raster.FillRectangle(X(bar.High) - 1, barY + 1, 2, BarThickness - 2, _theme.Foreground);
                Text(raster, glyphs, layout.ValueX, rowY + (RowHeight - ch) / 2, ValueText(bar), _theme.Foreground);
            }
        }

        return PngEncoder.Encode(raster);
    }

    /// <summary>The chart as an SVG, with the same geometry as the PNG for a 9 × 18 pixel cell.</summary>
    public string RenderSvg(string title, int cellWidth = 9, int cellHeight = 18)
    {
        var layout = Measure(cellWidth, cellHeight);
        var s = new StringBuilder();
        string N(double v) => v.ToString("0.##", CultureInfo.InvariantCulture);
        string E(string t) => t.Replace("&", "&amp;").Replace("<", "&lt;").Replace(">", "&gt;").Replace("\"", "&quot;");
        void T(double x, double y, string text, Rgb color, string anchor = "start") =>
            s.Append($"<text x=\"{N(x)}\" y=\"{N(y + cellHeight * 0.75)}\" fill=\"{color.Hex}\" text-anchor=\"{anchor}\">{E(text)}</text>\n");

        s.Append($"<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{layout.Width}\" height=\"{layout.Height}\" viewBox=\"0 0 {layout.Width} {layout.Height}\" role=\"img\" aria-label=\"{E(title)}\">\n");
        s.Append($"<style>text{{font-family:ui-monospace,SFMono-Regular,Menlo,Consolas,monospace;font-size:{N(cellHeight * 0.78)}px;white-space:pre}}</style>\n");
        s.Append($"<rect width=\"{layout.Width}\" height=\"{layout.Height}\" fill=\"{_theme.Background.Hex}\" stroke=\"{_theme.Border.Hex}\"/>\n");
        s.Append($"<rect width=\"{layout.Width}\" height=\"{TitleBarHeight}\" fill=\"{_theme.Chrome.Hex}\"/>\n");
        T(layout.Width / 2.0, (TitleBarHeight - cellHeight) / 2.0, title, _theme.ChromeText, "middle");

        var x = (double)layout.LabelX;
        foreach (var group in _legend)
        {
            s.Append($"<rect x=\"{N(x)}\" y=\"{N(layout.LegendY + (cellHeight - 12) / 2.0)}\" width=\"12\" height=\"12\" fill=\"{_colors[group].Hex}\"/>\n");
            x += 18;
            T(x, layout.LegendY, group, _theme.Foreground);
            x += (group.Length + 3) * cellWidth;
        }

        T(x, layout.LegendY, $"(whiskers: 99% CI; unit: {Unit})", _theme.ChromeText);

        foreach (var (panel, top, axisMax, step) in layout.Panels)
        {
            T(layout.LabelX, top, panel.Title, _theme.Foreground);
            var barsTop = top + cellHeight + 4;
            var barsBottom = barsTop + panel.Bars.Count * RowHeight;
            double X(double v) => layout.PlotX + v / axisMax * PlotWidth;
            for (var t = 0.0; t <= axisMax + step / 2; t += step)
            {
                s.Append($"<rect x=\"{N(X(t))}\" y=\"{barsTop}\" width=\"1\" height=\"{barsBottom - barsTop}\" fill=\"{_theme.Border.Hex}\"/>\n");
                T(X(t), barsBottom + 2, Tick(t), _theme.ChromeText, "middle");
            }

            for (var i = 0; i < panel.Bars.Count; i++)
            {
                var bar = panel.Bars[i];
                var rowY = barsTop + i * RowHeight;
                var barY = rowY + (RowHeight - BarThickness) / 2;
                var w = Math.Max(1, X(bar.Value) - layout.PlotX);
                var r = Math.Min(Radius, w);
                s.Append("<g>");
                s.Append($"<title>{E(bar.Label)}: {E(ValueText(bar))} {E(Unit)} (99% CI)</title>");
                // Square at the baseline, rounded at the data end.
                s.Append($"<path d=\"M{N(layout.PlotX)},{barY}h{N(w - r)}a{N(r)},{N(r)} 0 0 1 {N(r)},{N(r)}v{BarThickness - 2 * r}a{N(r)},{N(r)} 0 0 1 -{N(r)},{N(r)}h-{N(w - r)}z\" fill=\"{_colors[bar.Group].Hex}\"/>");
                var mid = barY + BarThickness / 2.0 - 1;
                s.Append($"<rect x=\"{N(X(bar.Low))}\" y=\"{N(mid)}\" width=\"{N(Math.Max(2, X(bar.High) - X(bar.Low)))}\" height=\"2\" fill=\"{_theme.Foreground.Hex}\"/>");
                s.Append($"<rect x=\"{N(X(bar.Low))}\" y=\"{barY + 1}\" width=\"2\" height=\"{BarThickness - 2}\" fill=\"{_theme.Foreground.Hex}\"/>");
                s.Append($"<rect x=\"{N(X(bar.High) - 1)}\" y=\"{barY + 1}\" width=\"2\" height=\"{BarThickness - 2}\" fill=\"{_theme.Foreground.Hex}\"/>");
                s.Append("</g>\n");
                T(layout.PlotX - cellWidth, rowY + (RowHeight - cellHeight) / 2.0, bar.Label, _theme.Foreground, "end");
                T(layout.ValueX, rowY + (RowHeight - cellHeight) / 2.0, ValueText(bar), _theme.Foreground);
            }
        }

        s.Append("</svg>\n");
        return s.ToString();
    }

    private static void Text(Raster raster, IGlyphSource glyphs, int x, int y, string text, Rgb color)
    {
        var i = 0;
        foreach (var rune in text.EnumerateRunes())
        {
            if (rune.Value != ' ' && glyphs.TryGetGlyph(rune, out var coverage))
            {
                for (var gy = 0; gy < glyphs.CellHeight; gy++)
                {
                    for (var gx = 0; gx < glyphs.CellWidth; gx++)
                    {
                        var value = coverage[gy * glyphs.CellWidth + gx];
                        if (value != 0)
                            raster.BlendPixel(x + i * glyphs.CellWidth + gx, y + gy, color, value / 255.0);
                    }
                }
            }

            i++;
        }
    }

    /// <summary>A bar square at its baseline (left) and rounded with <see cref="Radius"/> at its data end (right).</summary>
    private static void RoundedEndBar(Raster raster, int x, int y, int width, int height, Rgb color)
    {
        var r = Math.Min(Radius, Math.Min(width, height / 2));
        for (var py = 0; py < height; py++)
        {
            for (var px = 0; px < width; px++)
            {
                // Distance into the rounded corners at the right end.
                var dx = px - (width - r);
                var dy = py < r ? r - py : py >= height - r ? py - (height - r - 1) : 0;
                if (dx >= 0 && dy > 0)
                {
                    var d = Math.Sqrt((dx + 0.5) * (dx + 0.5) + (dy - 0.5) * (dy - 0.5));
                    var coverage = Math.Clamp(r - d + 0.5, 0, 1);
                    if (coverage > 0)
                        raster.BlendPixel(x + px, y + py, color, coverage);
                    continue;
                }

                raster.SetPixel(x + px, y + py, color);
            }
        }
    }

    private static void Outline(Raster raster, int x, int y, int width, int height, Rgb color)
    {
        raster.FillRectangle(x, y, width, 1, color);
        raster.FillRectangle(x, y + height - 1, width, 1, color);
        raster.FillRectangle(x, y, 1, height, color);
        raster.FillRectangle(x + width - 1, y, 1, height, color);
    }
}
