using System.Buffers.Binary;
using System.IO.Compression;
using System.Text;
using System.Text.RegularExpressions;
using System.Xml.Linq;
using Crossdock.TermRecord.Recording;
using Crossdock.TermRecord.Rendering;
using Crossdock.TermRecord.Terminal;

namespace Crossdock.TermRecord.Tests;

public partial class RenderingTests
{
    private static readonly XNamespace Svg = "http://www.w3.org/2000/svg";

    private static TerminalRecording Animated() => TerminalRecording.FromEvents("demo <run> & check", 30, 4,
    [
        new OutputEvent(100, "plain "),
        new OutputEvent(400, "\e[31mred\e[0m \e[1;32mbold green\e[0m\n"),
        new OutputEvent(900, "\e[44mon blue\e[0m a<b&c\n"),
    ]);

    [Fact]
    public void An_animated_svg_is_well_formed_xml_with_one_group_and_one_keyframe_per_frame()
    {
        var recording = Animated();
        var svg = new SvgRenderer(Theme.Dark).Render(recording);
        var document = XDocument.Parse(svg);

        Assert.Equal(Svg + "svg", document.Root!.Name);
        Assert.Equal("demo <run> & check", document.Root.Element(Svg + "title")!.Value);
        var strip = document.Descendants(Svg + "g").Single(g => (string?)g.Attribute("class") == "strip");
        Assert.Equal(recording.Frames.Count, strip.Elements(Svg + "g").Count());

        var style = document.Root.Element(Svg + "style")!.Value;
        Assert.Contains($"animation:play {recording.DurationMs}ms step-end infinite", style);
        Assert.Equal(recording.Frames.Count + 1, KeyframePattern().Matches(style).Count); // one per frame, plus 100%
        for (var i = 0; i < recording.Frames.Count; i++)
        {
            var percent = 100.0 * recording.Frames[i].StartMs / recording.DurationMs;
            Assert.Contains($"{percent.ToString("0.####", System.Globalization.CultureInfo.InvariantCulture)}%{{transform:translateX(", style);
        }
    }

    [Fact]
    public void Text_stays_text_with_its_colors_attributes_and_backgrounds()
    {
        var svg = new SvgRenderer(Theme.Dark).Render(Animated());
        var document = XDocument.Parse(svg);
        var texts = document.Descendants(Svg + "text").ToList();

        var red = texts.First(t => t.Value == "red");
        Assert.Equal(Theme.Dark.Palette(1).Hex, (string?)red.Attribute("fill"));
        var bold = texts.First(t => t.Value == "bold green");
        Assert.Equal(Theme.Dark.Palette(2).Hex, (string?)bold.Attribute("fill"));
        Assert.Equal("b", (string?)bold.Attribute("class"));
        Assert.Equal((10 * SvgRenderer.CellWidth).ToString("0.##", System.Globalization.CultureInfo.InvariantCulture), (string?)bold.Attribute("textLength"));
        Assert.Contains(texts, t => t.Value == "a<b&c"); // escaped in the file, intact once parsed
        Assert.Contains(document.Descendants(Svg + "rect"), r => (string?)r.Attribute("fill") == Theme.Dark.Palette(4).Hex);
        Assert.DoesNotContain(document.Descendants(), e => e.Name.LocalName is "image" or "script" or "foreignObject");
    }

    [Fact]
    public void Each_distinct_line_is_defined_once_and_frames_reuse_it()
    {
        var events = Enumerable.Range(0, 50).Select(i => new OutputEvent(i * 100, i % 2 == 0 ? "\rtick" : "\rtock"));
        var recording = TerminalRecording.FromEvents("t", 20, 2, events);
        var document = XDocument.Parse(new SvgRenderer(Theme.Dark).Render(recording));

        Assert.Equal(2, document.Descendants(Svg + "defs").Single().Elements(Svg + "g").Count());
        Assert.Equal(recording.Frames.Count, document.Descendants(Svg + "use").Count()); // one line per frame
    }

    [Fact]
    public void A_still_svg_has_one_frame_and_no_animation()
    {
        var recording = Cli.Still("table", "| a | b |\n|---|---|\n| \e[32m1\e[0m | 2 |", columns: null);
        var svg = new SvgRenderer(Theme.Dark).Render(recording);
        var document = XDocument.Parse(svg);

        Assert.Equal(9, recording.Columns);
        Assert.Equal(3, recording.Rows);
        Assert.DoesNotContain("@keyframes", svg);
        Assert.Contains(document.Descendants(Svg + "text"), t => t.Value == "1" && (string?)t.Attribute("fill") == Theme.Dark.Palette(2).Hex);
    }

    [Fact]
    public void Characters_xml_does_not_allow_are_replaced()
    {
        Assert.Equal("a�b&lt;&amp;&gt;&quot;", SvgRenderer.Escape("a\u0001b<&>\""));
    }

    // ---- PNG ----

    /// <summary>A glyph source for tests: 4×6 cells, every glyph a solid 2×3 block; no glyph for '?'.</summary>
    private sealed class BlockGlyphs : IGlyphSource
    {
        private readonly byte[] _block = new byte[24];

        public BlockGlyphs()
        {
            for (var y = 1; y < 4; y++)
            {
                for (var x = 1; x < 3; x++)
                    _block[y * 4 + x] = 255;
            }
        }

        public int CellWidth => 4;

        public int CellHeight => 6;

        public int Baseline => 4;

        public bool TryGetGlyph(Rune rune, out ReadOnlySpan<byte> coverage)
        {
            coverage = rune.Value == '?' ? default : _block;
            return rune.Value != '?';
        }
    }

    [Fact]
    public void The_png_has_a_valid_signature_chunks_crcs_and_size()
    {
        var screen = Snapshot(10, 2, "ab\n\e[41mc\e[0m");
        var png = new PngRenderer(Theme.Dark, new BlockGlyphs()).Render("t", screen);

        Assert.True(png.AsSpan(0, 8).SequenceEqual(PngEncoder.Signature));
        var chunks = ReadChunks(png);
        Assert.Equal(["IHDR", "IDAT", "IEND"], chunks.Select(c => c.Type));
        Assert.All(chunks, c => Assert.True(c.CrcValid, $"{c.Type} CRC"));

        var width = 2 * PngRenderer.Padding + 10 * 4;
        var height = PngRenderer.TitleBarHeight + 2 * PngRenderer.Padding + 2 * 6;
        var header = chunks[0].Data;
        Assert.Equal(width, BinaryPrimitives.ReadInt32BigEndian(header));
        Assert.Equal(height, BinaryPrimitives.ReadInt32BigEndian(header.AsSpan(4)));
        Assert.Equal([8, 2, 0, 0, 0], header[8..]);
    }

    [Fact]
    public void The_png_pixels_show_backgrounds_and_glyphs_in_their_colors()
    {
        var screen = Snapshot(10, 2, "ab\n\e[41mc\e[0m?");
        var png = new PngRenderer(Theme.Dark, new BlockGlyphs()).Render("t", screen);
        var pixels = Decode(png, out var width, out var height);

        Rgb At(int x, int y)
        {
            var row = y * (1 + width * 3);
            Assert.Equal(0, pixels[row]); // filter type none
            var i = row + 1 + x * 3;
            return new Rgb(pixels[i], pixels[i + 1], pixels[i + 2]);
        }

        var top = PngRenderer.TitleBarHeight + PngRenderer.Padding;
        var left = PngRenderer.Padding;
        Assert.Equal(Theme.Dark.Background, At(left, top)); // a corner of the 'a' cell is background
        Assert.Equal(Theme.Dark.Foreground, At(left + 1, top + 1)); // its block is foreground
        Assert.Equal(Theme.Dark.Palette(1), At(left, top + 6)); // 'c' on red: background red
        Assert.Equal(Theme.Dark.Foreground, At(left + 4 + 1, top + 6 + 2)); // '?' has no glyph: its box outline
        Assert.Equal(Theme.Dark.Chrome, At(width / 2, 2));
        Assert.Equal(Theme.Dark.Border, At(0, height - 1));
    }

    [Fact]
    public void Crc32_matches_the_standard_check_value()
    {
        Assert.Equal(0xCBF43926u, Crc32.Compute("123456789"u8));
        Assert.Equal(0u, Crc32.Compute([]));
    }

    private static ScreenSnapshot Snapshot(int columns, int rows, string text)
    {
        var screen = new Screen(columns, rows);
        screen.Write(text);
        return screen.Snapshot();
    }

    private sealed record Chunk(string Type, byte[] Data, bool CrcValid);

    private static List<Chunk> ReadChunks(byte[] png)
    {
        var chunks = new List<Chunk>();
        var position = 8;
        while (position < png.Length)
        {
            var length = BinaryPrimitives.ReadInt32BigEndian(png.AsSpan(position));
            var type = Encoding.ASCII.GetString(png, position + 4, 4);
            var data = png.AsSpan(position + 8, length).ToArray();
            var crc = BinaryPrimitives.ReadUInt32BigEndian(png.AsSpan(position + 8 + length));
            chunks.Add(new Chunk(type, data, crc == Crc32.Compute(png.AsSpan(position + 4, 4 + length))));
            position += 12 + length;
        }

        Assert.Equal(png.Length, position);
        return chunks;
    }

    private static byte[] Decode(byte[] png, out int width, out int height)
    {
        var chunks = ReadChunks(png);
        width = BinaryPrimitives.ReadInt32BigEndian(chunks[0].Data);
        height = BinaryPrimitives.ReadInt32BigEndian(chunks[0].Data.AsSpan(4));
        using var zlib = new ZLibStream(new MemoryStream(chunks.Single(c => c.Type == "IDAT").Data), CompressionMode.Decompress);
        using var output = new MemoryStream();
        zlib.CopyTo(output);
        var pixels = output.ToArray();
        Assert.Equal(height * (1 + width * 3), pixels.Length);
        return pixels;
    }

    [GeneratedRegex(@"[\d.]+%\{transform:translateX\(")]
    private static partial Regex KeyframePattern();
}
