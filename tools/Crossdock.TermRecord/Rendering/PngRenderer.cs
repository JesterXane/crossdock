using System.Text;
using Crossdock.TermRecord.Terminal;

namespace Crossdock.TermRecord.Rendering;

/// <summary>Where the PNG renderer gets the pixels of each character.</summary>
internal interface IGlyphSource
{
    /// <summary>The width of a character cell in pixels.</summary>
    int CellWidth { get; }

    /// <summary>The height of a character cell in pixels.</summary>
    int CellHeight { get; }

    /// <summary>The row of the baseline in a cell, counted from its top (underlines go just below it).</summary>
    int Baseline { get; }

    /// <summary>
    /// The coverage of <paramref name="rune"/> in a cell: CellWidth × CellHeight values, row by row, 0 (background) to
    /// 255 (foreground). False when the source has no glyph for it.
    /// </summary>
    bool TryGetGlyph(Rune rune, out ReadOnlySpan<byte> coverage);
}

/// <summary>
/// Draws one screen (the last frame of a recording) as a PNG: the same window, colors and layout as the SVG, with each
/// character's pixels taken from an <see cref="IGlyphSource"/>. Bold is drawn by also drawing the glyph one pixel to the
/// right; a character the source lacks is drawn as an outlined box.
/// </summary>
internal sealed class PngRenderer(Theme theme, IGlyphSource glyphs)
{
    public const int Padding = 16;
    public const int TitleBarHeight = 34;

    public Raster Rasterize(string title, ScreenSnapshot screen)
    {
        var cellWidth = glyphs.CellWidth;
        var cellHeight = glyphs.CellHeight;
        var width = 2 * Padding + screen.Columns * cellWidth;
        var height = TitleBarHeight + 2 * Padding + screen.Lines.Count * cellHeight;
        var raster = new Raster(width, height, theme.Background);

        // The window: title bar, border, the three dots and the title.
        raster.FillRectangle(0, 0, width, TitleBarHeight, theme.Chrome);
        raster.FillRectangle(0, TitleBarHeight, width, 1, theme.Border);
        DrawBorder(raster, theme.Border);
        DrawDot(raster, 20, TitleBarHeight / 2, Rgb.Parse("#ff5f57"));
        DrawDot(raster, 40, TitleBarHeight / 2, Rgb.Parse("#febc2e"));
        DrawDot(raster, 60, TitleBarHeight / 2, Rgb.Parse("#28c840"));
        var titleRunes = title.EnumerateRunes().ToArray();
        var titleX = (width - titleRunes.Length * cellWidth) / 2;
        var titleY = (TitleBarHeight - cellHeight) / 2;
        for (var i = 0; i < titleRunes.Length; i++)
            DrawGlyph(raster, titleX + i * cellWidth, titleY, titleRunes[i], theme.ChromeText, bold: false);

        var top = TitleBarHeight + Padding;
        for (var row = 0; row < screen.Lines.Count; row++)
        {
            var column = 0;
            foreach (var run in screen.Lines[row].Runs)
            {
                var (foreground, background, defaultBackground) = theme.Resolve(run.Style);
                foreach (var rune in run.Text.EnumerateRunes())
                {
                    var x = Padding + column * cellWidth;
                    var y = top + row * cellHeight;
                    if (!defaultBackground)
                        raster.FillRectangle(x, y, cellWidth, cellHeight, background);
                    if (rune.Value != ' ')
                        DrawGlyph(raster, x, y, rune, foreground, run.Style.Attributes.HasFlag(TextAttributes.Bold));
                    if (run.Style.Attributes.HasFlag(TextAttributes.Underline))
                        raster.FillRectangle(x, y + Math.Min(glyphs.Baseline + 2, cellHeight - 1), cellWidth, 1, foreground);
                    if (run.Style.Attributes.HasFlag(TextAttributes.Strikethrough))
                        raster.FillRectangle(x, y + cellHeight / 2, cellWidth, 1, foreground);
                    column++;
                }
            }
        }

        return raster;
    }

    public byte[] Render(string title, ScreenSnapshot screen) => PngEncoder.Encode(Rasterize(title, screen));

    private void DrawGlyph(Raster raster, int x, int y, Rune rune, Rgb color, bool bold)
    {
        if (!glyphs.TryGetGlyph(rune, out var coverage))
        {
            // No glyph: an outlined box, as terminals draw a missing character.
            var w = glyphs.CellWidth;
            var h = glyphs.CellHeight;
            raster.FillRectangle(x + 1, y + 2, w - 2, 1, color);
            raster.FillRectangle(x + 1, y + h - 3, w - 2, 1, color);
            raster.FillRectangle(x + 1, y + 2, 1, h - 4, color);
            raster.FillRectangle(x + w - 2, y + 2, 1, h - 4, color);
            return;
        }

        for (var gy = 0; gy < glyphs.CellHeight; gy++)
        {
            for (var gx = 0; gx < glyphs.CellWidth; gx++)
            {
                var value = coverage[gy * glyphs.CellWidth + gx];
                if (value == 0)
                    continue;
                raster.BlendPixel(x + gx, y + gy, color, value / 255.0);
                if (bold)
                    raster.BlendPixel(x + gx + 1, y + gy, color, value / 255.0);
            }
        }
    }

    private static void DrawBorder(Raster raster, Rgb color)
    {
        raster.FillRectangle(0, 0, raster.Width, 1, color);
        raster.FillRectangle(0, raster.Height - 1, raster.Width, 1, color);
        raster.FillRectangle(0, 0, 1, raster.Height, color);
        raster.FillRectangle(raster.Width - 1, 0, 1, raster.Height, color);
    }

    private static void DrawDot(Raster raster, int cx, int cy, Rgb color)
    {
        // A filled circle of radius 6, edges smoothed by 4x4 supersampling.
        const double radius = 6;
        for (var y = cy - 7; y <= cy + 7; y++)
        {
            for (var x = cx - 7; x <= cx + 7; x++)
            {
                var inside = 0;
                for (var sy = 0; sy < 4; sy++)
                {
                    for (var sx = 0; sx < 4; sx++)
                    {
                        var dx = x + (sx + 0.5) / 4 - (cx + 0.5);
                        var dy = y + (sy + 0.5) / 4 - (cy + 0.5);
                        if (dx * dx + dy * dy <= radius * radius)
                            inside++;
                    }
                }

                raster.BlendPixel(x, y, color, inside / 16.0);
            }
        }
    }
}
