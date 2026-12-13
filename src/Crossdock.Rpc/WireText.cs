using System.Globalization;
using System.Text;

namespace Crossdock.Rpc;

/// <summary>
/// The text forms of the scalars that JSON has no type for (wiki ARCH-RPC-Format, "JSON mapping"), a port of Rust's
/// <c>arch_wire::text</c>. Every reader returns null (or false) for text that is not in its form; the caller reports
/// <c>bad-format</c>, or <c>out-of-range</c> where the form is right and the value is not.
/// </summary>
public static class WireText
{
    /// <summary>Ticks (100 ns) per second.</summary>
    public const long TicksPerSecond = 10_000_000;

    /// <summary>Ticks per day.</summary>
    public const long TicksPerDay = 86_400 * TicksPerSecond;

    /// <summary>The last tick of 9999-12-31, in ticks since 0001-01-01T00:00:00Z.</summary>
    public const long MaxInstantTicks = 3_155_378_975_999_999_999;

    // -----------------------------------------------------------------------------------------------------------
    // Numbers

    /// <summary>
    /// The shortest decimal that reads back to <paramref name="v"/>, with no exponent (<c>1.5</c>, <c>-0</c>,
    /// <c>100</c>). Only for finite values. .NET's default formatting gives the shortest round-trippable digits
    /// (since .NET Core 3.0); they are rewritten here in plain notation, as Rust's <c>Display</c> writes them.
    /// </summary>
    public static string F64Text(double v) => Plain(v.ToString("R", CultureInfo.InvariantCulture));

    /// <summary>As <see cref="F64Text"/>, for <c>float32</c>: the shortest digits that read back to the same float.</summary>
    public static string F32Text(float v) => Plain(v.ToString("R", CultureInfo.InvariantCulture));

    /// <summary>Rewrites .NET's <c>[-]d[.ddd][E±n]</c> in plain notation.</summary>
    private static string Plain(string s)
    {
        var e = s.IndexOf('E');
        if (e < 0)
        {
            return s;
        }

        var neg = s.StartsWith('-');
        var mantissa = s[(neg ? 1 : 0)..e];
        var exp = int.Parse(s[(e + 1)..], NumberStyles.AllowLeadingSign, CultureInfo.InvariantCulture);
        var dot = mantissa.IndexOf('.');
        var digits = dot < 0 ? mantissa : mantissa.Remove(dot, 1);
        var point = (dot < 0 ? mantissa.Length : dot) + exp; // digits before the decimal point
        string body;
        if (point <= 0)
        {
            body = "0." + new string('0', -point) + digits;
        }
        else if (point >= digits.Length)
        {
            body = digits + new string('0', point - digits.Length);
        }
        else
        {
            body = digits[..point] + "." + digits[point..];
        }

        return (neg ? "-" : string.Empty) + body;
    }

    private static bool PlainInteger(string d) =>
        d.Length > 0 && d.All(char.IsAsciiDigit) && (d == "0" || d[0] != '0');

    /// <summary><c>-?(0|[1-9][0-9]*)</c> as a long; null if the text is not of that form or out of range.</summary>
    public static long? ParseI64(string s)
    {
        var digits = s.StartsWith('-') ? s[1..] : s;
        if (!PlainInteger(digits) || s == "-0")
        {
            return null;
        }

        return long.TryParse(s, NumberStyles.AllowLeadingSign, CultureInfo.InvariantCulture, out var v) ? v : null;
    }

    /// <summary><c>0|[1-9][0-9]*</c> as a ulong.</summary>
    public static ulong? ParseU64(string s)
    {
        if (!PlainInteger(s))
        {
            return null;
        }

        return ulong.TryParse(s, NumberStyles.None, CultureInfo.InvariantCulture, out var v) ? v : null;
    }

    /// <summary>
    /// A decimal's unscaled value at <paramref name="scale"/>, in plain notation with exactly <paramref name="scale"/>
    /// fraction digits: 150 at 2 is <c>1.50</c>, -5 at 2 is <c>-0.05</c>, 7 at 0 is <c>7</c>.
    /// </summary>
    public static string DecimalText(Int128 unscaled, int scale)
    {
        var neg = unscaled < 0;
        var digits = (neg ? (UInt128)(-(unscaled + 1)) + 1 : (UInt128)unscaled).ToString(CultureInfo.InvariantCulture);
        var sign = neg ? "-" : string.Empty;
        if (scale == 0)
        {
            return sign + digits;
        }

        var padded = digits.Length <= scale ? new string('0', scale + 1 - digits.Length) + digits : digits;
        return $"{sign}{padded[..^scale]}.{padded[^scale..]}";
    }

    /// <summary>Why a decimal's text was refused.</summary>
    public enum DecimalTextError
    {
        None,

        /// <summary>Not <c>-?(0|[1-9][0-9]*)(\.[0-9]+)?</c>.</summary>
        Form,

        /// <summary>More fraction digits than the scale, or 10^precision or more in absolute value.</summary>
        Range,
    }

    /// <summary>
    /// Reads <c>-?(0|[1-9][0-9]*)(\.[0-9]+)?</c> with at most <paramref name="scale"/> fraction digits, as the
    /// unscaled value at <paramref name="scale"/>, below 10^precision in absolute value. <c>-0</c> reads as 0.
    /// </summary>
    public static DecimalTextError ParseDecimal(string s, int precision, int scale, out Int128 value)
    {
        value = 0;
        var neg = s.StartsWith('-');
        var body = neg ? s[1..] : s;
        var dot = body.IndexOf('.');
        var intPart = dot < 0 ? body : body[..dot];
        if (!PlainInteger(intPart))
        {
            return DecimalTextError.Form;
        }

        var frac = string.Empty;
        if (dot >= 0)
        {
            frac = body[(dot + 1)..];
            if (frac.Length == 0 || !frac.All(char.IsAsciiDigit))
            {
                return DecimalTextError.Form;
            }
        }

        if (frac.Length > scale)
        {
            return DecimalTextError.Range;
        }

        Int128 v = 0;
        foreach (var c in intPart + frac + new string('0', scale - frac.Length))
        {
            try
            {
                v = checked((v * 10) + (c - '0'));
            }
            catch (OverflowException)
            {
                return DecimalTextError.Range;
            }
        }

        if (v >= Pow10(precision))
        {
            return DecimalTextError.Range;
        }

        value = neg ? -v : v;
        return DecimalTextError.None;
    }

    /// <summary>10^n, for n up to 38.</summary>
    public static Int128 Pow10(int n)
    {
        Int128 v = 1;
        for (var i = 0; i < n; i++)
        {
            v *= 10;
        }

        return v;
    }

    // -----------------------------------------------------------------------------------------------------------
    // Binary and UUIDs

    private const string B64 = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

    /// <summary>Standard base64 with padding (RFC 4648 §4).</summary>
    public static string Base64(ReadOnlySpan<byte> b)
    {
        var sb = new StringBuilder((b.Length + 2) / 3 * 4);
        for (var i = 0; i < b.Length; i += 3)
        {
            var len = Math.Min(3, b.Length - i);
            var n = (b[i] << 16) | ((len > 1 ? b[i + 1] : 0) << 8) | (len > 2 ? b[i + 2] : 0);
            for (var k = 0; k < 4; k++)
            {
                sb.Append(k <= len ? B64[(n >> (18 - (6 * k))) & 63] : '=');
            }
        }

        return sb.ToString();
    }

    /// <summary>
    /// Reads standard base64 with padding. Refused: a length that is not a multiple of 4, characters outside the
    /// alphabet, padding anywhere but the end, and non-zero bits in the last character before the padding, which
    /// RFC 4648 §3.5 lets a decoder refuse, so each byte string has exactly one text.
    /// </summary>
    public static byte[]? ParseBase64(string s)
    {
        if (s.Length % 4 != 0)
        {
            return null;
        }

        var out_ = new List<byte>(s.Length / 4 * 3);
        var chunks = s.Length / 4;
        for (var ci = 0; ci < chunks; ci++)
        {
            var chunk = s.AsSpan(ci * 4, 4);
            var pad = 0;
            for (var k = 3; k >= 0 && chunk[k] == '='; k--)
            {
                pad++;
            }

            if (pad > 2 || (pad > 0 && ci != chunks - 1))
            {
                return null;
            }

            var n = 0;
            for (var k = 0; k < 4 - pad; k++)
            {
                var v = B64.IndexOf(chunk[k]);
                if (v < 0)
                {
                    return null;
                }

                n = (n << 6) | v;
            }

            n <<= 6 * pad;
            byte[] bytes = [(byte)(n >> 16), (byte)(n >> 8), (byte)n];
            var keep = 3 - pad;
            for (var k = keep; k < 3; k++)
            {
                if (pad > 0 && bytes[k] != 0)
                {
                    return null;
                }
            }

            out_.AddRange(bytes.AsSpan(0, keep));
        }

        return out_.ToArray();
    }

    /// <summary>Lowercase hex, two digits per byte.</summary>
    public static string Hex(ReadOnlySpan<byte> b) => Convert.ToHexStringLower(b);

    /// <summary>Reads hex, two digits per byte; <paramref name="lowerOnly"/> refuses uppercase.</summary>
    public static byte[]? ParseHex(string s, bool lowerOnly)
    {
        static int Digit(char c, bool lowerOnly) => c switch
        {
            >= '0' and <= '9' => c - '0',
            >= 'a' and <= 'f' => c - 'a' + 10,
            >= 'A' and <= 'F' when !lowerOnly => c - 'A' + 10,
            _ => -1,
        };

        if (s.Length % 2 != 0)
        {
            return null;
        }

        var out_ = new byte[s.Length / 2];
        for (var i = 0; i < out_.Length; i++)
        {
            int hi = Digit(s[2 * i], lowerOnly), lo = Digit(s[(2 * i) + 1], lowerOnly);
            if (hi < 0 || lo < 0)
            {
                return null;
            }

            out_[i] = (byte)((hi << 4) | lo);
        }

        return out_;
    }

    /// <summary>
    /// The UUID's 16 bytes in RFC 9562 order (the order of its hyphenated text), which cxw writes. .NET's
    /// <see cref="Guid.ToByteArray()"/> uses another order by default, so the big-endian form is used here.
    /// </summary>
    public static byte[] UuidBytes(Guid g) => g.ToByteArray(bigEndian: true);

    /// <summary>The UUID of 16 bytes in RFC 9562 order.</summary>
    public static Guid UuidOf(ReadOnlySpan<byte> b) => new(b, bigEndian: true);

    /// <summary><c>xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx</c>, lowercase.</summary>
    public static string UuidText(Guid g) => g.ToString("D");

    /// <summary>Reads the hyphenated form, in either case.</summary>
    public static Guid? ParseUuid(string s)
    {
        if (s.Length != 36 || s[8] != '-' || s[13] != '-' || s[18] != '-' || s[23] != '-')
        {
            return null;
        }

        var b = ParseHex(s.Replace("-", string.Empty, StringComparison.Ordinal), lowerOnly: false);
        return b is { Length: 16 } ? UuidOf(b) : null;
    }

    // -----------------------------------------------------------------------------------------------------------
    // Dates and times

    /// <summary>Exactly <paramref name="n"/> ASCII digits as a number, or -1.</summary>
    private static int Digits(ReadOnlySpan<char> s, int n)
    {
        if (s.Length != n)
        {
            return -1;
        }

        var v = 0;
        foreach (var c in s)
        {
            if (!char.IsAsciiDigit(c))
            {
                return -1;
            }

            v = (v * 10) + (c - '0');
        }

        return v;
    }

    /// <summary><c>YYYY-MM-DD</c> of a day.</summary>
    public static string DateText(DateOnly d) => d.ToString("yyyy-MM-dd", CultureInfo.InvariantCulture);

    /// <summary>Reads <c>YYYY-MM-DD</c>, 0001-01-01 to 9999-12-31, a real calendar day.</summary>
    public static DateOnly? ParseDate(ReadOnlySpan<char> s)
    {
        if (s.Length != 10 || s[4] != '-' || s[7] != '-')
        {
            return null;
        }

        int y = Digits(s[0..4], 4), m = Digits(s[5..7], 2), d = Digits(s[8..10], 2);
        if (y < 1 || m < 1 || m > 12 || d < 1 || d > DateTime.DaysInMonth(y, m))
        {
            return null;
        }

        return new DateOnly(y, m, d);
    }

    /// <summary>
    /// <c>hh:mm:ss</c>, then <c>.</c> and 1 to 7 fraction digits with no trailing zeros when the ticks are not whole
    /// seconds.
    /// </summary>
    public static string TimeText(long ticks)
    {
        var secs = ticks / TicksPerSecond;
        var sb = new StringBuilder(
            string.Create(CultureInfo.InvariantCulture, $"{secs / 3600:00}:{secs / 60 % 60:00}:{secs % 60:00}"));
        AppendFraction(sb, ticks % TicksPerSecond);
        return sb.ToString();
    }

    private static void AppendFraction(StringBuilder sb, long frac)
    {
        if (frac != 0)
        {
            sb.Append('.').Append(frac.ToString("0000000", CultureInfo.InvariantCulture).TrimEnd('0'));
        }
    }

    /// <summary>Reads 1 to 7 fraction digits as ticks, or -1.</summary>
    private static long Fraction(ReadOnlySpan<char> b)
    {
        if (b.Length is 0 or > 7)
        {
            return -1;
        }

        long v = 0;
        foreach (var c in b)
        {
            if (!char.IsAsciiDigit(c))
            {
                return -1;
            }

            v = (v * 10) + (c - '0');
        }

        for (var i = b.Length; i < 7; i++)
        {
            v *= 10;
        }

        return v;
    }

    /// <summary>Reads <c>hh:mm:ss[.f{1,7}]</c>, 00:00:00 to 23:59:59.9999999, as ticks since midnight.</summary>
    public static long? ParseTime(ReadOnlySpan<char> s)
    {
        if (s.Length < 8 || s[2] != ':' || s[5] != ':')
        {
            return null;
        }

        int h = Digits(s[0..2], 2), m = Digits(s[3..5], 2), sec = Digits(s[6..8], 2);
        if (h is < 0 or > 23 || m is < 0 or > 59 || sec is < 0 or > 59)
        {
            return null;
        }

        long frac = 0;
        if (s.Length > 8)
        {
            if (s[8] != '.')
            {
                return null;
            }

            frac = Fraction(s[9..]);
            if (frac < 0)
            {
                return null;
            }
        }

        return (((h * 3600) + (m * 60) + sec) * TicksPerSecond) + frac;
    }

    /// <summary>RFC 3339 in UTC with <c>Z</c>: <c>YYYY-MM-DDThh:mm:ss[.f{1,7}]Z</c>.</summary>
    public static string InstantText(long utcTicks) =>
        $"{DateText(DateOnly.FromDayNumber((int)(utcTicks / TicksPerDay)))}T{TimeText(utcTicks % TicksPerDay)}Z";

    /// <summary>Why an instant's text was refused.</summary>
    public enum InstantTextError
    {
        None,
        Form,

        /// <summary>In form, but outside 0001-01-01T00:00:00Z to 9999-12-31T23:59:59.9999999Z in UTC.</summary>
        Range,
    }

    /// <summary>
    /// Reads RFC 3339 <c>date-time</c> (RFC 3339 §5.6) with 1 to 7 fraction digits and <c>Z</c> or <c>±hh:mm</c>,
    /// converted to UTC ticks since 0001-01-01T00:00:00Z. <c>T</c> and <c>Z</c> may be lowercase, as RFC 3339 §5.6
    /// allows. Leap seconds (<c>:60</c>) are refused: ticks have no place for them.
    /// </summary>
    public static InstantTextError ParseInstant(string s, out long utcTicks)
    {
        utcTicks = 0;
        if (s.Length < 20 || s[10] is not ('T' or 't'))
        {
            return InstantTextError.Form;
        }

        if (ParseDate(s.AsSpan(0, 10)) is not { } day)
        {
            return InstantTextError.Form;
        }

        var rest = s.AsSpan(11);
        var zoneAt = rest.IndexOfAny("Zz+-");
        if (zoneAt < 0 || ParseTime(rest[..zoneAt]) is not { } time)
        {
            return InstantTextError.Form;
        }

        var zone = rest[zoneAt..];
        long offsetMinutes;
        if (zone is "Z" or "z")
        {
            offsetMinutes = 0;
        }
        else if (zone.Length == 6 && zone[3] == ':')
        {
            int h = Digits(zone[1..3], 2), m = Digits(zone[4..6], 2);
            if (h is < 0 or > 23 || m is < 0 or > 59)
            {
                return InstantTextError.Form;
            }

            offsetMinutes = zone[0] == '-' ? -((h * 60) + m) : (h * 60) + m;
        }
        else
        {
            return InstantTextError.Form;
        }

        var local = (day.DayNumber * TicksPerDay) + time;
        var utc = local - (offsetMinutes * 60 * TicksPerSecond);
        if (utc is < 0 or > MaxInstantTicks)
        {
            return InstantTextError.Range;
        }

        utcTicks = utc;
        return InstantTextError.None;
    }

    /// <summary>
    /// Seconds with an <c>s</c> suffix, no trailing zeros, at most 7 fraction digits: <c>1.5s</c>,
    /// <c>-0.0000001s</c>, <c>60s</c>, <c>0s</c>.
    /// </summary>
    public static string DurationText(long ticks)
    {
        var a = ticks < 0 ? (ulong)(-(ticks + 1)) + 1 : (ulong)ticks;
        var per = (ulong)TicksPerSecond;
        var sb = new StringBuilder(ticks < 0 ? "-" : string.Empty);
        sb.Append((a / per).ToString(CultureInfo.InvariantCulture));
        AppendFraction(sb, (long)(a % per));
        return sb.Append('s').ToString();
    }

    /// <summary>Why a duration's text was refused.</summary>
    public enum DurationTextError
    {
        None,
        Form,

        /// <summary>In form, but more ticks than a long holds.</summary>
        Range,
    }

    /// <summary>Reads <c>-?(0|[1-9][0-9]*)(\.[0-9]{1,7})?s</c> as ticks. <c>-0s</c> reads as 0.</summary>
    public static DurationTextError ParseDuration(string s, out long ticks)
    {
        ticks = 0;
        if (!s.EndsWith('s'))
        {
            return DurationTextError.Form;
        }

        var body = s[..^1];
        var neg = body.StartsWith('-');
        if (neg)
        {
            body = body[1..];
        }

        var dot = body.IndexOf('.');
        var intPart = dot < 0 ? body : body[..dot];
        long frac = 0;
        if (dot >= 0)
        {
            frac = Fraction(body.AsSpan(dot + 1));
            if (frac < 0)
            {
                return DurationTextError.Form;
            }
        }

        if (!PlainInteger(intPart))
        {
            return DurationTextError.Form;
        }

        if (!Int128.TryParse(intPart, NumberStyles.None, CultureInfo.InvariantCulture, out var secs)
            || secs > long.MaxValue)
        {
            return DurationTextError.Range;
        }

        var total = (secs * TicksPerSecond) + frac;
        var v = neg ? -total : total;
        if (v < long.MinValue || v > long.MaxValue)
        {
            return DurationTextError.Range;
        }

        ticks = (long)v;
        return DurationTextError.None;
    }
}
