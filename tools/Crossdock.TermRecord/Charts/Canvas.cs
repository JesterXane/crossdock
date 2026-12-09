using System.Globalization;
using System.Text;
using Crossdock.TermRecord.Rendering;

namespace Crossdock.TermRecord.Charts;

internal enum Anchor
{
    Start,
    Middle,
    End,
}

/// <summary>
/// What a chart draws with. A chart draws once on each of <see cref="SvgCanvas"/> and <see cref="RasterCanvas"/>, so its
/// SVG and its PNG have the same layout. Text is monospace with a 9-pixel advance on both: the PNG's 9x18 font, and the
/// SVG's monospace font at 15 px (0.6 em).
/// </summary>
internal interface ICanvas
{
    const int CharWidth = 9;
    const int TextHeight = 18;

    void Rect(double x, double y, double width, double height, Rgb fill);

    void Line(double x1, double y1, double x2, double y2, Rgb color);

    void Disc(double cx, double cy, double radius, Rgb fill);

    void Ring(double cx, double cy, double radius, Rgb color);

    /// <summary>Text whose baseline-free box starts at <paramref name="top"/>, anchored at <paramref name="x"/>.</summary>
    void Text(double x, double top, string text, Rgb color, Anchor anchor = Anchor.Start);
}

/// <summary>Draws a chart as SVG markup.</summary>
internal sealed class SvgCanvas : ICanvas
{
    private const string FontFamily = "ui-monospace, SFMono-Regular, 'SF Mono', Menlo, Consolas, 'Liberation Mono', 'DejaVu Sans Mono', monospace";
    private readonly StringBuilder _body = new();
    private readonly int _width;
    private readonly int _height;
    private readonly string _title;

    public SvgCanvas(int width, int height, string title, Rgb background)
    {
        (_width, _height, _title) = (width, height, title);
        Rect(0, 0, width, height, background);
    }

    public void Rect(double x, double y, double width, double height, Rgb fill) =>
        _body.Append(CultureInfo.InvariantCulture,
            $"<rect x=\"{N(x)}\" y=\"{N(y)}\" width=\"{N(width)}\" height=\"{N(height)}\" fill=\"{fill.Hex}\"/>\n");

    public void Line(double x1, double y1, double x2, double y2, Rgb color) =>
        _body.Append(CultureInfo.InvariantCulture,
            $"<line x1=\"{N(x1 + 0.5)}\" y1=\"{N(y1 + 0.5)}\" x2=\"{N(x2 + 0.5)}\" y2=\"{N(y2 + 0.5)}\" stroke=\"{color.Hex}\"/>\n");

    public void Disc(double cx, double cy, double radius, Rgb fill) =>
        _body.Append(CultureInfo.InvariantCulture,
            $"<circle cx=\"{N(cx + 0.5)}\" cy=\"{N(cy + 0.5)}\" r=\"{N(radius)}\" fill=\"{fill.Hex}\"/>\n");

    public void Ring(double cx, double cy, double radius, Rgb color) =>
        _body.Append(CultureInfo.InvariantCulture,
            $"<circle cx=\"{N(cx + 0.5)}\" cy=\"{N(cy + 0.5)}\" r=\"{N(radius)}\" fill=\"none\" stroke=\"{color.Hex}\" stroke-width=\"2\"/>\n");

    public void Text(double x, double top, string text, Rgb color, Anchor anchor = Anchor.Start)
    {
        var a = anchor switch { Anchor.Middle => "middle", Anchor.End => "end", _ => "start" };
        var length = text.EnumerateRunes().Count() * ICanvas.CharWidth;
        _body.Append(CultureInfo.InvariantCulture,
            $"<text x=\"{N(x)}\" y=\"{N(top + 14)}\" text-anchor=\"{a}\" textLength=\"{length}\" fill=\"{color.Hex}\">{Escape(text)}</text>\n");
    }

    public override string ToString() =>
        $"<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{_width}\" height=\"{_height}\" viewBox=\"0 0 {_width} {_height}\" role=\"img\" aria-label=\"{Escape(_title)}\">\n" +
        $"<title>{Escape(_title)}</title>\n<style>text{{font-family:{FontFamily};font-size:15px;white-space:pre}}</style>\n" +
        _body + "</svg>\n";

    private static string N(double v) => v.ToString("0.##", CultureInfo.InvariantCulture);

    private static string Escape(string s) =>
        s.Replace("&", "&amp;", StringComparison.Ordinal).Replace("<", "&lt;", StringComparison.Ordinal)
            .Replace(">", "&gt;", StringComparison.Ordinal).Replace("\"", "&quot;", StringComparison.Ordinal);
}

/// <summary>Draws a chart into a <see cref="Raster"/> for PNG output, text from a glyph source.</summary>
internal sealed class RasterCanvas(Raster raster, IGlyphSource glyphs) : ICanvas
{
    public Raster Raster => raster;

    public void Rect(double x, double y, double width, double height, Rgb fill) =>
        raster.FillRectangle((int)Math.Round(x), (int)Math.Round(y), (int)Math.Round(width), (int)Math.Round(height), fill);

    public void Line(double x1, double y1, double x2, double y2, Rgb color)
    {
        // One pixel wide, every pixel the line passes nearest to (a DDA over the longer axis).
        var steps = (int)Math.Ceiling(Math.Max(Math.Abs(x2 - x1), Math.Abs(y2 - y1)));
        for (var i = 0; i <= steps; i++)
        {
            var t = steps == 0 ? 0 : (double)i / steps;
            raster.SetPixel((int)Math.Round(x1 + (x2 - x1) * t), (int)Math.Round(y1 + (y2 - y1) * t), color);
        }
    }

    public void Disc(double cx, double cy, double radius, Rgb fill) => Coverage(cx, cy, radius, fill, d => d <= radius);

    public void Ring(double cx, double cy, double radius, Rgb color) =>
        Coverage(cx, cy, radius + 1, color, d => d >= radius - 1 && d <= radius + 1);

    public void Text(double x, double top, string text, Rgb color, Anchor anchor = Anchor.Start)
    {
        var runes = text.EnumerateRunes().ToArray();
        var width = runes.Length * glyphs.CellWidth;
        var left = (int)Math.Round(anchor switch { Anchor.Middle => x - width / 2.0, Anchor.End => x - width, _ => x });
        for (var i = 0; i < runes.Length; i++)
        {
            if (!glyphs.TryGetGlyph(runes[i], out var coverage))
                continue;
            for (var gy = 0; gy < glyphs.CellHeight; gy++)
            {
                for (var gx = 0; gx < glyphs.CellWidth; gx++)
                {
                    var value = coverage[gy * glyphs.CellWidth + gx];
                    if (value != 0)
                        raster.BlendPixel(left + i * glyphs.CellWidth + gx, (int)Math.Round(top) + gy, color, value / 255.0);
                }
            }
        }
    }

    /// <summary>Fills the pixels around a centre where <paramref name="inside"/> holds, edges smoothed by 4x4
    /// supersampling.</summary>
    private void Coverage(double cx, double cy, double reach, Rgb color, Func<double, bool> inside)
    {
        for (var y = (int)Math.Floor(cy - reach - 1); y <= (int)Math.Ceiling(cy + reach + 1); y++)
        {
            for (var x = (int)Math.Floor(cx - reach - 1); x <= (int)Math.Ceiling(cx + reach + 1); x++)
            {
                var hits = 0;
                for (var sy = 0; sy < 4; sy++)
                {
                    for (var sx = 0; sx < 4; sx++)
                    {
                        var dx = x + (sx + 0.5) / 4 - (cx + 0.5);
                        var dy = y + (sy + 0.5) / 4 - (cy + 0.5);
                        if (inside(Math.Sqrt(dx * dx + dy * dy)))
                            hits++;
                    }
                }
                raster.BlendPixel(x, y, color, hits / 16.0);
            }
        }
    }
}
