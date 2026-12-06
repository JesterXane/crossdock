using Crossdock.TermRecord.Terminal;

namespace Crossdock.TermRecord.Rendering;

/// <summary>An RGB color.</summary>
internal readonly record struct Rgb(byte R, byte G, byte B)
{
    public string Hex => $"#{R:x2}{G:x2}{B:x2}";

    public static Rgb Parse(string hex) => new(
        Convert.ToByte(hex[1..3], 16), Convert.ToByte(hex[3..5], 16), Convert.ToByte(hex[5..7], 16));

    /// <summary>This color mixed with <paramref name="other"/>: 0 is this color, 1 is the other.</summary>
    public Rgb Mix(Rgb other, double amount) => new(
        (byte)Math.Round(R + (other.R - R) * amount),
        (byte)Math.Round(G + (other.G - G) * amount),
        (byte)Math.Round(B + (other.B - B) * amount));
}

/// <summary>The colors a recording is drawn with: a dark theme close to GitHub's dark terminal colors.</summary>
internal sealed class Theme
{
    public static Theme Dark { get; } = new(
        background: "#0d1117", foreground: "#c9d1d9", chrome: "#161b22", chromeText: "#8b949e", border: "#30363d",
        ansi:
        [
            "#484f58", "#ff7b72", "#3fb950", "#d29922", "#58a6ff", "#bc8cff", "#39c5cf", "#b1bac4",
            "#6e7681", "#ffa198", "#56d364", "#e3b341", "#79c0ff", "#d2a8ff", "#56d4dd", "#f0f6fc",
        ]);

    private readonly Rgb[] _palette = new Rgb[256];

    private Theme(string background, string foreground, string chrome, string chromeText, string border, string[] ansi)
    {
        Background = Rgb.Parse(background);
        Foreground = Rgb.Parse(foreground);
        Chrome = Rgb.Parse(chrome);
        ChromeText = Rgb.Parse(chromeText);
        Border = Rgb.Parse(border);
        for (var i = 0; i < 16; i++)
            _palette[i] = Rgb.Parse(ansi[i]);

        // The xterm 256-color palette: a 6x6x6 color cube, then 24 grays.
        byte Level(int v) => (byte)(v == 0 ? 0 : 55 + v * 40);
        for (var i = 16; i < 232; i++)
        {
            var n = i - 16;
            _palette[i] = new Rgb(Level(n / 36), Level(n / 6 % 6), Level(n % 6));
        }

        for (var i = 232; i < 256; i++)
        {
            var gray = (byte)(8 + (i - 232) * 10);
            _palette[i] = new Rgb(gray, gray, gray);
        }
    }

    public Rgb Background { get; }

    public Rgb Foreground { get; }

    public Rgb Chrome { get; }

    public Rgb ChromeText { get; }

    public Rgb Border { get; }

    public Rgb Palette(int index) => _palette[index];

    /// <summary>The colors a cell of <paramref name="style"/> is drawn with, after inverse and dim are applied.</summary>
    public (Rgb Foreground, Rgb Background, bool DefaultBackground) Resolve(CellStyle style)
    {
        var foreground = Resolve(style.Foreground, Foreground);
        var background = Resolve(style.Background, Background);
        var defaultBackground = style.Background.Kind == ColorKind.Default;
        if (style.Attributes.HasFlag(TextAttributes.Inverse))
        {
            (foreground, background) = (background, foreground);
            defaultBackground = false;
        }

        if (style.Attributes.HasFlag(TextAttributes.Dim))
            foreground = foreground.Mix(background, 0.4);
        return (foreground, background, defaultBackground);
    }

    private Rgb Resolve(TerminalColor color, Rgb fallback) => color.Kind switch
    {
        ColorKind.Indexed => _palette[color.Index],
        ColorKind.Rgb => new Rgb(color.R, color.G, color.B),
        _ => fallback,
    };
}
