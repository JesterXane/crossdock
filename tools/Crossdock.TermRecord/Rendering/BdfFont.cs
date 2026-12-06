using System.Globalization;
using System.Text;

namespace Crossdock.TermRecord.Rendering;

/// <summary>
/// A bitmap font read from a BDF file (Glyph Bitmap Distribution Format 2.1), used as the PNG renderer's glyph source.
/// </summary>
/// <remarks>
/// <para>
/// Only what a fixed-width terminal font needs is read: the font's cell (FONTBOUNDINGBOX, FONT_ASCENT, FONT_DESCENT) and,
/// for each character, its code point (ENCODING), its box (BBX) and its bitmap (BITMAP, one hexadecimal row per line,
/// most significant bit leftmost, each row padded to whole bytes). Every glyph is placed in the cell by its box offset
/// against the baseline, and pixels outside the cell are clipped. Characters with no Unicode code point (ENCODING -1)
/// are skipped. Other keywords are ignored.
/// </para>
/// <para>A malformed file throws <see cref="FormatException"/> naming the line.</para>
/// </remarks>
internal sealed class BdfFont : IGlyphSource
{
    private readonly Dictionary<int, byte[]> _glyphs;

    private BdfFont(int cellWidth, int cellHeight, int baseline, Dictionary<int, byte[]> glyphs)
    {
        CellWidth = cellWidth;
        CellHeight = cellHeight;
        Baseline = baseline;
        _glyphs = glyphs;
    }

    public int CellWidth { get; }

    public int CellHeight { get; }

    public int Baseline { get; }

    /// <summary>The number of characters the font has a glyph for.</summary>
    public int GlyphCount => _glyphs.Count;

    public bool TryGetGlyph(Rune rune, out ReadOnlySpan<byte> coverage)
    {
        if (_glyphs.TryGetValue(rune.Value, out var glyph))
        {
            coverage = glyph;
            return true;
        }

        coverage = default;
        return false;
    }

    /// <summary>Reads a BDF font.</summary>
    public static BdfFont Parse(TextReader reader)
    {
        var lineNumber = 0;
        string? Next()
        {
            var line = reader.ReadLine();
            if (line is not null)
                lineNumber++;
            return line;
        }

        FormatException Error(string message) => new($"BDF line {lineNumber}: {message}");

        int[] Numbers(string[] fields, int count)
        {
            if (fields.Length != count + 1)
                throw Error($"{fields[0]} needs {count} numbers.");
            var numbers = new int[count];
            for (var i = 0; i < count; i++)
            {
                if (!int.TryParse(fields[i + 1], NumberStyles.AllowLeadingSign, CultureInfo.InvariantCulture, out numbers[i]))
                    throw Error($"'{fields[i + 1]}' is not a whole number.");
            }

            return numbers;
        }

        var first = Next();
        if (first is null || !first.StartsWith("STARTFONT ", StringComparison.Ordinal))
            throw Error("a BDF file starts with STARTFONT.");

        int? boxWidth = null, boxHeight = null, boxDescent = null, ascent = null, descent = null;
        var glyphs = new Dictionary<int, byte[]>();
        string? line;
        while ((line = Next()) is not null)
        {
            var fields = line.Split(' ', StringSplitOptions.RemoveEmptyEntries);
            if (fields.Length == 0)
                continue;
            switch (fields[0])
            {
                case "FONTBOUNDINGBOX":
                    var box = Numbers(fields, 4);
                    (boxWidth, boxHeight, boxDescent) = (box[0], box[1], -box[3]);
                    break;
                case "FONT_ASCENT":
                    ascent = Numbers(fields, 1)[0];
                    break;
                case "FONT_DESCENT":
                    descent = Numbers(fields, 1)[0];
                    break;
                case "STARTCHAR":
                    if (boxWidth is null || boxHeight is null)
                        throw Error("STARTCHAR comes before FONTBOUNDINGBOX.");
                    var cellAscent = ascent ?? boxHeight.Value - boxDescent!.Value;
                    var cellHeight = cellAscent + (descent ?? boxDescent!.Value);
                    ReadGlyph(boxWidth.Value, cellHeight, cellAscent);
                    break;
                case "ENDFONT":
                    if (boxWidth is null || boxHeight is null)
                        throw Error("the font has no FONTBOUNDINGBOX.");
                    var fontAscent = ascent ?? boxHeight.Value - boxDescent!.Value;
                    return new BdfFont(boxWidth.Value, fontAscent + (descent ?? boxDescent!.Value), fontAscent, glyphs);
            }
        }

        throw Error("the file ends before ENDFONT.");

        void ReadGlyph(int cellWidth, int cellHeight, int cellAscent)
        {
            int? encoding = null;
            int[]? bbx = null;
            string? glyphLine;
            while ((glyphLine = Next()) is not null)
            {
                var fields = glyphLine.Split(' ', StringSplitOptions.RemoveEmptyEntries);
                if (fields.Length == 0)
                    continue;
                switch (fields[0])
                {
                    case "ENCODING":
                        // "ENCODING -1 n" marks a glyph outside the font's encoding; only the first number matters.
                        if (fields.Length < 2 || !int.TryParse(fields[1], NumberStyles.AllowLeadingSign, CultureInfo.InvariantCulture, out var code))
                            throw Error("ENCODING needs a number.");
                        encoding = code;
                        break;
                    case "BBX":
                        bbx = Numbers(fields, 4);
                        if (bbx[0] < 0 || bbx[1] < 0)
                            throw Error("BBX has a negative size.");
                        break;
                    case "BITMAP":
                        if (encoding is null)
                            throw Error("BITMAP comes before ENCODING.");
                        if (bbx is null)
                            throw Error("BITMAP comes before BBX.");
                        var coverage = ReadBitmap(bbx, cellWidth, cellHeight, cellAscent);
                        if (encoding.Value is >= 0 and <= 0x10FFFF)
                            glyphs[encoding.Value] = coverage;
                        return;
                    case "ENDCHAR":
                        throw Error("ENDCHAR before BITMAP.");
                }
            }

            throw Error("the file ends inside a character.");
        }

        byte[] ReadBitmap(int[] bbx, int cellWidth, int cellHeight, int cellAscent)
        {
            var (width, height, offsetX, offsetY) = (bbx[0], bbx[1], bbx[2], bbx[3]);
            var coverage = new byte[cellWidth * cellHeight];
            var top = cellAscent - (offsetY + height);
            var hexDigits = (width + 7) / 8 * 2;
            for (var row = 0; row < height; row++)
            {
                var hex = Next()?.Trim() ?? throw Error("the file ends inside a bitmap.");
                if (hex == "ENDCHAR")
                    throw Error($"the bitmap has {row} rows; BBX says {height}.");
                if (hex.Length < hexDigits)
                    throw Error($"a bitmap row needs {hexDigits} hexadecimal digits for {width} pixels.");
                var y = top + row;
                for (var column = 0; column < width; column++)
                {
                    var digit = HexValue(hex[column / 4]);
                    if ((digit & (8 >> (column % 4))) == 0)
                        continue;
                    var x = offsetX + column;
                    if (x >= 0 && x < cellWidth && y >= 0 && y < cellHeight)
                        coverage[y * cellWidth + x] = 255;
                }

                for (var i = width / 4; i < hexDigits; i++)
                    HexValue(hex[i]);
            }

            var end = Next()?.Trim();
            if (end != "ENDCHAR")
                throw Error($"expected ENDCHAR after {height} bitmap rows.");
            return coverage;
        }

        int HexValue(char c) => c switch
        {
            >= '0' and <= '9' => c - '0',
            >= 'A' and <= 'F' => c - 'A' + 10,
            >= 'a' and <= 'f' => c - 'a' + 10,
            _ => throw Error($"'{c}' is not a hexadecimal digit."),
        };
    }

    /// <summary>Reads a BDF font from a file.</summary>
    public static BdfFont Load(string path)
    {
        using var reader = new StreamReader(path, Encoding.ASCII);
        return Parse(reader);
    }
}
