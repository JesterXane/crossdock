using System.Text;

namespace Crossdock.TermRecord.Rendering;

/// <summary>The glyph sources the PNG renderer can use.</summary>
internal static class GlyphSources
{
    /// <summary>The name of the embedded font file (Fonts/9x18.bdf; see Fonts/NOTICE.txt for its source and license).</summary>
    public const string DefaultFontResource = "Crossdock.TermRecord.Fonts.9x18.bdf";

    private static readonly Lazy<BdfFont> DefaultFont = new(LoadDefault);

    /// <summary>
    /// The glyph source for PNG output: the public-domain X11 misc-fixed 9x18 font, embedded in this tool. Its 9 × 18 pixel
    /// cell is the closest of the misc-fixed sizes to the SVG's 8.4 × 19 pixel cell, and it has every character the
    /// recordings show.
    /// </summary>
    public static IGlyphSource Default => DefaultFont.Value;

    private static BdfFont LoadDefault()
    {
        using var stream = typeof(GlyphSources).Assembly.GetManifestResourceStream(DefaultFontResource)
            ?? throw new InvalidOperationException($"The font resource {DefaultFontResource} is missing from {typeof(GlyphSources).Assembly.GetName().Name}.");
        using var reader = new StreamReader(stream, Encoding.ASCII);
        return BdfFont.Parse(reader);
    }
}
