using System.Globalization;
using Crossdock.TermRecord.Rendering;

namespace Crossdock.TermRecord.Charts;

/// <summary>One labelled value of a <see cref="ValuesChart"/>; <see cref="Value"/> is null when it was not measured.</summary>
public sealed record LabelledValue(string Label, double? Value);

/// <summary>
/// The <c>chart values</c> chart (JAM-954, proof decision D2): one bar per labelled value, for numbers that the
/// result format does not hold, such as the MVCC spike's peak version-store bytes. One series, so one colour and no
/// legend; each bar is named on its left and its value is printed at its tip in text colour. A value that was not
/// measured gets no bar and the text "not measured".
/// </summary>
public static class ValuesChart
{
    private static readonly Theme Theme = Theme.Dark;
    private static readonly Rgb Muted = Rgb.Parse("#8b949e");

    /// <summary>The bar colour: the dataviz reference palette's first categorical slot in its dark step, which passes
    /// the skill's validator (lightness band, chroma floor, 3:1 contrast) on the theme's background, #0d1117.</summary>
    private static readonly Rgb Bar = Rgb.Parse("#338ced");

    /// <summary>
    /// Reads the tab-separated input: one <c>label&lt;TAB&gt;value</c> per line, the value a non-negative number in the
    /// invariant culture or <c>-</c> for not measured. Blank lines and lines starting with <c>#</c> are skipped.
    /// </summary>
    public static List<LabelledValue> Parse(string text)
    {
        var values = new List<LabelledValue>();
        var lines = text.Replace("\r\n", "\n", StringComparison.Ordinal).Split('\n');
        for (var i = 0; i < lines.Length; i++)
        {
            var line = lines[i];
            if (line.Length == 0 || line.StartsWith('#'))
                continue;
            var fields = line.Split('\t');
            if (fields.Length != 2 || fields[0].Length == 0)
                throw new InvalidDataException($"line {i + 1}: expected 'label<TAB>value', found '{line}'.");
            if (fields[1] == "-")
            {
                values.Add(new LabelledValue(fields[0], null));
                continue;
            }
            if (!double.TryParse(fields[1], NumberStyles.AllowDecimalPoint | NumberStyles.AllowExponent, CultureInfo.InvariantCulture, out var v)
                || !double.IsFinite(v))
                throw new InvalidDataException($"line {i + 1}: '{fields[1]}' is not a non-negative number or '-'.");
            values.Add(new LabelledValue(fields[0], v));
        }
        if (values.Count == 0)
            throw new InvalidDataException("the input has no values.");
        return values;
    }

    /// <summary>A value with 3 significant digits: decimal multiples (kB, MB, GB, TB) for <c>bytes</c>, otherwise the
    /// number followed by the unit.</summary>
    public static string Format(double value, string unit)
    {
        if (unit == "bytes")
        {
            var (scaled, prefix) = value switch
            {
                < 1e3 => (value, "B"),
                < 1e6 => (value / 1e3, "kB"),
                < 1e9 => (value / 1e6, "MB"),
                < 1e12 => (value / 1e9, "GB"),
                _ => (value / 1e12, "TB"),
            };
            return prefix == "B" ? value.ToString("0", CultureInfo.InvariantCulture) + " B" : Digits(scaled) + " " + prefix;
        }
        return Digits(value) + " " + unit;
    }

    private static string Digits(double v)
    {
        var digits = v >= 100 ? 0 : v >= 10 ? 1 : 2;
        return v.ToString("F" + digits, CultureInfo.InvariantCulture);
    }

    public static ChartImage Draw(IReadOnlyList<LabelledValue> values, string unit, string title)
    {
        const int width = 1100;
        var height = 96 + values.Count * 28 + 36;
        var svg = new SvgCanvas(width, height, title, Theme.Background);
        Draw(svg, values, unit, title);
        var raster = new RasterCanvas(new Raster(width, height, Theme.Background), GlyphSources.Default);
        Draw(raster, values, unit, title);
        return new ChartImage(title, svg.ToString(), PngEncoder.Encode(raster.Raster));
    }

    private static void Draw(ICanvas c, IReadOnlyList<LabelledValue> values, string unit, string title)
    {
        const double nameX = 24, barLeft = 520, barRight = 940, valueGap = 8;
        c.Text(24, 16, Fit(title, 118), Theme.Foreground);
        c.Text(24, 40, unit == "bytes" ? "bytes, decimal multiples; one bar per value" : $"{unit}; one bar per value", Muted);
        var max = values.Max(v => v.Value ?? 0);
        double X(double v) => max > 0 ? barLeft + v / max * (barRight - barLeft) : barLeft;
        // The baseline every bar grows from.
        c.Rect(barLeft - 1, 76, 1, values.Count * 28, Theme.Border);
        var y = 80.0;
        foreach (var v in values)
        {
            c.Text(nameX, y, Fit(v.Label, 54), Theme.Foreground);
            if (v.Value is { } value)
            {
                var end = X(value);
                c.Rect(barLeft, y + 3, end - barLeft, 12, Bar);
                c.Text(end + valueGap, y, Format(value, unit), Muted);
            }
            else
            {
                c.Text(barLeft + valueGap, y, "not measured", Muted);
            }
            y += 28;
        }
    }

    private static string Fit(string s, int chars) => s.Length <= chars ? s : s[..(chars - 1)] + "…";
}
