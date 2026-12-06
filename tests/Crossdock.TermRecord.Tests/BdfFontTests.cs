using System.Text;
using Crossdock.TermRecord.Rendering;
using Crossdock.TermRecord.Terminal;

namespace Crossdock.TermRecord.Tests;

public class BdfFontTests
{
    // A 4 x 6 cell (ascent 5, descent 1) with three glyphs: 'A' fills its box, 'b' is a smaller box placed by its
    // offsets, and an unencoded glyph (ENCODING -1) that must be skipped.
    private const string TinyFont = """
        STARTFONT 2.1
        FONT -Test-Tiny-Medium-R-Normal--6-60-75-75-C-40-ISO10646-1
        SIZE 6 75 75
        FONTBOUNDINGBOX 4 6 0 -1
        STARTPROPERTIES 2
        FONT_ASCENT 5
        FONT_DESCENT 1
        ENDPROPERTIES
        CHARS 3
        STARTCHAR A
        ENCODING 65
        SWIDTH 666 0
        DWIDTH 4 0
        BBX 4 6 0 -1
        BITMAP
        60
        90
        F0
        90
        90
        00
        ENDCHAR
        STARTCHAR b
        ENCODING 98
        SWIDTH 666 0
        DWIDTH 4 0
        BBX 2 2 1 0
        BITMAP
        C0
        40
        ENDCHAR
        STARTCHAR unencoded
        ENCODING -1 7
        SWIDTH 666 0
        DWIDTH 4 0
        BBX 4 6 0 -1
        BITMAP
        F0
        F0
        F0
        F0
        F0
        F0
        ENDCHAR
        ENDFONT
        """;

    private static BdfFont Tiny() => BdfFont.Parse(new StringReader(TinyFont));

    private static string Picture(ReadOnlySpan<byte> coverage, int width)
    {
        var text = new StringBuilder();
        for (var i = 0; i < coverage.Length; i++)
        {
            text.Append(coverage[i] == 255 ? '#' : coverage[i] == 0 ? '.' : '?');
            if (i % width == width - 1)
                text.Append('|');
        }

        return text.ToString();
    }

    [Fact]
    public void The_cell_comes_from_the_bounding_box_ascent_and_descent()
    {
        var font = Tiny();

        Assert.Equal(4, font.CellWidth);
        Assert.Equal(6, font.CellHeight);
        Assert.Equal(5, font.Baseline);
        Assert.Equal(2, font.GlyphCount);
    }

    [Fact]
    public void A_glyph_bitmap_is_read_row_by_row_with_the_leftmost_bit_first()
    {
        Assert.True(Tiny().TryGetGlyph(new Rune('A'), out var coverage));

        Assert.Equal(".##.|#..#|####|#..#|#..#|....|", Picture(coverage, 4));
    }

    [Fact]
    public void A_smaller_glyph_is_placed_in_the_cell_by_its_offsets_from_the_baseline()
    {
        Assert.True(Tiny().TryGetGlyph(new Rune('b'), out var coverage));

        // BBX 2 2 1 0: two pixels wide, one pixel in from the left, its bottom row on the baseline (row 4 of 0..5).
        Assert.Equal("....|....|....|.##.|..#.|....|", Picture(coverage, 4));
    }

    [Fact]
    public void A_missing_character_is_reported_as_missing_and_unencoded_glyphs_are_skipped()
    {
        var font = Tiny();

        Assert.False(font.TryGetGlyph(new Rune('Z'), out _));
        Assert.False(font.TryGetGlyph(new Rune(7), out _));
    }

    [Fact]
    public void Line_endings_do_not_matter()
    {
        var font = BdfFont.Parse(new StringReader(TinyFont.Replace("\r\n", "\n", StringComparison.Ordinal).Replace("\n", "\r\n", StringComparison.Ordinal)));

        Assert.True(font.TryGetGlyph(new Rune('A'), out var coverage));
        Assert.Equal(".##.|#..#|####|#..#|#..#|....|", Picture(coverage, 4));
    }

    [Theory]
    [InlineData("BBX 4 6 0 -1", "BBX 4 x 0 -1", "not a whole number")]
    [InlineData("BITMAP\n60\n90\nF0\n90\n90\n00\nENDCHAR\nSTARTCHAR b", "BITMAP\n60\n90\nENDCHAR\nSTARTCHAR b", "bitmap has 2 rows")]
    [InlineData("60\n90\nF0", "60\nZ0\nF0", "not a hexadecimal digit")]
    [InlineData("ENDFONT", "", "ends before ENDFONT")]
    public void A_malformed_font_is_rejected_with_its_line(string from, string to, string message)
    {
        var text = TinyFont.Replace("\r\n", "\n", StringComparison.Ordinal);
        var index = text.IndexOf(from, StringComparison.Ordinal);
        Assert.True(index >= 0, from);
        var broken = string.Concat(text.AsSpan(0, index), to, text.AsSpan(index + from.Length));

        var error = Assert.Throws<FormatException>(() => BdfFont.Parse(new StringReader(broken)));

        Assert.Contains("BDF line ", error.Message, StringComparison.Ordinal);
        Assert.Contains(message, error.Message, StringComparison.Ordinal);
    }

    [Fact]
    public void The_embedded_font_is_the_9x18_cell_and_has_every_character_the_recordings_use()
    {
        var font = GlyphSources.Default;

        Assert.Equal(9, font.CellWidth);
        Assert.Equal(18, font.CellHeight);
        Assert.Equal(14, font.Baseline);
        // Printable ASCII, then the characters the narrator, BenchmarkDotNet and the test runner print.
        var needed = Enumerable.Range(0x20, 0x5F).Concat([0xB1, 0xB5, 0x3BC, 0xD7, 0x2014, 0x2026, 0x2022, 0x2192, 0x2500, 0x2502,
            0x250C, 0x2588, 0x2591, 0x2592, 0x2593, 0x2713, 0x2717, 0x25B6]);
        foreach (var codePoint in needed)
            Assert.True(font.TryGetGlyph(new Rune(codePoint), out _), $"U+{codePoint:X4} is missing");
    }

    [Fact]
    public void The_png_draws_a_missing_character_as_a_box_and_a_known_one_from_the_font()
    {
        var font = Tiny();
        var screen = new Screen(2, 1);
        screen.Write("A☃");
        var raster = new PngRenderer(Theme.Dark, font).Rasterize("", screen.Snapshot());
        var top = PngRenderer.TitleBarHeight + PngRenderer.Padding;
        var left = PngRenderer.Padding;
        var foreground = Theme.Dark.Foreground;
        var background = Theme.Dark.Background;

        // 'A': its top row is .##.
        Assert.Equal(background, raster[left, top]);
        Assert.Equal(foreground, raster[left + 1, top]);
        Assert.Equal(foreground, raster[left + 2, top]);
        // The snowman is not in the font: an outlined box inset one pixel from the cell's sides, two from its top.
        var box = left + font.CellWidth;
        Assert.Equal(foreground, raster[box + 1, top + 2]);
        Assert.Equal(foreground, raster[box + font.CellWidth - 2, top + 2]);
        Assert.Equal(foreground, raster[box + 1, top + font.CellHeight - 3]);
        Assert.Equal(background, raster[box + 1, top + 1]);
    }

    [Fact]
    public void Bold_draws_the_glyph_again_one_pixel_to_the_right()
    {
        var font = Tiny();
        var plain = new Screen(1, 1);
        plain.Write("b");
        var bold = new Screen(1, 1);
        bold.Write("\e[1mb");
        var top = PngRenderer.TitleBarHeight + PngRenderer.Padding;
        var left = PngRenderer.Padding;

        var plainRaster = new PngRenderer(Theme.Dark, font).Rasterize("", plain.Snapshot());
        var boldRaster = new PngRenderer(Theme.Dark, font).Rasterize("", bold.Snapshot());

        // Row 4 of 'b' is ..#. : plain sets column 2 only; bold also sets column 3. Row 3 (.##.) grows to .###.
        Assert.Equal(Theme.Dark.Background, plainRaster[left + 3, top + 4]);
        Assert.NotEqual(Theme.Dark.Background, boldRaster[left + 2, top + 4]);
        Assert.NotEqual(Theme.Dark.Background, boldRaster[left + 3, top + 4]);
        Assert.Equal(Theme.Dark.Background, plainRaster[left + 3, top + 3]);
        Assert.NotEqual(Theme.Dark.Background, boldRaster[left + 3, top + 3]);
        Assert.Equal(Theme.Dark.Background, boldRaster[left, top + 3]);
    }
}
