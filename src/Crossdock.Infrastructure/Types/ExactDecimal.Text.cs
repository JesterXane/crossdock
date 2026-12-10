using System.Diagnostics.CodeAnalysis;
using System.Globalization;
using System.Numerics;

namespace Crossdock.Infrastructure.Types;

// Canonical text (wiki CrossDB-Storage-Format, "Canonical text"): decimal with exactly `scale` fraction digits,
// `-` only before a non-zero value. Parsing accepts exactly the canonical texts, so parse and format are inverses.
public readonly partial struct ExactDecimal
{
    private enum ParseStatus : byte
    {
        Ok,
        Format,
        Overflow,
    }

    /// <summary>
    /// The longest canonical text: a sign, 38 digits, a point and a leading <c>0</c> (−0.000…1 at scale 38 is
    /// 41 characters).
    /// </summary>
    public const int MaxTextLength = 41;

    /// <summary>The canonical text: exactly <see cref="Scale"/> fraction digits, <c>-</c> only before a non-zero value.</summary>
    public override string ToString()
    {
        Span<char> buffer = stackalloc char[MaxTextLength];
        TryFormatCore(buffer, out int written);
        return new string(buffer[..written]);
    }

    /// <summary>
    /// The canonical text. <paramref name="format"/> must be null or empty; <paramref name="formatProvider"/> is
    /// ignored: the text is always invariant (ASCII digits, <c>.</c> and <c>-</c>).
    /// </summary>
    /// <exception cref="FormatException"><paramref name="format"/> is not null or empty.</exception>
    public string ToString(string? format, IFormatProvider? formatProvider)
    {
        ValidateFormat(format);
        return ToString();
    }

    /// <summary>
    /// Writes the canonical text as UTF-16, without allocating. Returns false, writing nothing, if
    /// <paramref name="destination"/> is too short. <paramref name="format"/> must be empty;
    /// <paramref name="provider"/> is ignored (always invariant).
    /// </summary>
    /// <exception cref="FormatException"><paramref name="format"/> is not empty.</exception>
    public bool TryFormat(Span<char> destination, out int charsWritten, ReadOnlySpan<char> format = default, IFormatProvider? provider = null)
    {
        ValidateFormat(format);
        return TryFormatCore(destination, out charsWritten);
    }

    /// <summary>
    /// Writes the canonical text as UTF-8, without allocating. Returns false, writing nothing, if
    /// <paramref name="utf8Destination"/> is too short. <paramref name="format"/> must be empty;
    /// <paramref name="provider"/> is ignored (always invariant).
    /// </summary>
    /// <exception cref="FormatException"><paramref name="format"/> is not empty.</exception>
    public bool TryFormat(Span<byte> utf8Destination, out int bytesWritten, ReadOnlySpan<char> format = default, IFormatProvider? provider = null)
    {
        ValidateFormat(format);
        return TryFormatCore(utf8Destination, out bytesWritten);
    }

    /// <summary>
    /// Parses canonical text: <c>-</c>? then <c>0</c> or a digit 1–9 followed by digits, then optionally <c>.</c>
    /// and one or more digits. The written scale is kept (<c>12.50</c> has scale 2). ASCII digits only; no
    /// <c>+</c>, exponent, whitespace, group separator, leading zero, <c>.5</c>, <c>5.</c> or negative zero
    /// (<c>-0</c>, <c>-0.00</c>).
    /// </summary>
    /// <exception cref="ArgumentNullException"><paramref name="s"/> is null.</exception>
    /// <exception cref="FormatException">The text is not canonical text.</exception>
    /// <exception cref="OverflowException">More than 38 significant digits, or more than 38 fraction digits.</exception>
    public static ExactDecimal Parse(string s)
    {
        ArgumentNullException.ThrowIfNull(s);
        return Parse(s.AsSpan());
    }

    /// <inheritdoc cref="Parse(string)"/>
    public static ExactDecimal Parse(ReadOnlySpan<char> s) => Throw(ParseCore(s, out ExactDecimal result), result);

    /// <summary>Parses canonical text from UTF-8 bytes; see <see cref="Parse(string)"/>.</summary>
    /// <exception cref="FormatException">The text is not canonical text.</exception>
    /// <exception cref="OverflowException">More than 38 significant digits, or more than 38 fraction digits.</exception>
    public static ExactDecimal Parse(ReadOnlySpan<byte> utf8Text) => Throw(ParseCore(utf8Text, out ExactDecimal result), result);

    /// <summary>Parses canonical text; see <see cref="Parse(string)"/>. <paramref name="provider"/> is ignored (always invariant).</summary>
    public static ExactDecimal Parse(string s, IFormatProvider? provider) => Parse(s);

    /// <summary>Parses canonical text; see <see cref="Parse(string)"/>. <paramref name="provider"/> is ignored (always invariant).</summary>
    public static ExactDecimal Parse(ReadOnlySpan<char> s, IFormatProvider? provider) => Parse(s);

    /// <summary>Parses canonical UTF-8 text; see <see cref="Parse(string)"/>. <paramref name="provider"/> is ignored (always invariant).</summary>
    public static ExactDecimal Parse(ReadOnlySpan<byte> utf8Text, IFormatProvider? provider) => Parse(utf8Text);

    /// <summary>
    /// Parses canonical text; see <see cref="Parse(string)"/>. <paramref name="style"/> and
    /// <paramref name="provider"/> are ignored: the canonical grammar is always used.
    /// </summary>
    public static ExactDecimal Parse(string s, NumberStyles style, IFormatProvider? provider) => Parse(s);

    /// <inheritdoc cref="Parse(string, NumberStyles, IFormatProvider?)"/>
    public static ExactDecimal Parse(ReadOnlySpan<char> s, NumberStyles style, IFormatProvider? provider) => Parse(s);

    /// <inheritdoc cref="Parse(string, NumberStyles, IFormatProvider?)"/>
    public static ExactDecimal Parse(ReadOnlySpan<byte> utf8Text, NumberStyles style, IFormatProvider? provider) => Parse(utf8Text);

    /// <summary>Parses canonical text (see <see cref="Parse(string)"/>) without throwing or allocating.</summary>
    public static bool TryParse([NotNullWhen(true)] string? s, out ExactDecimal result)
    {
        if (s is null)
        {
            result = default;
            return false;
        }

        return TryParse(s.AsSpan(), out result);
    }

    /// <inheritdoc cref="TryParse(string?, out ExactDecimal)"/>
    public static bool TryParse(ReadOnlySpan<char> s, out ExactDecimal result) => ParseCore(s, out result) == ParseStatus.Ok;

    /// <summary>Parses canonical UTF-8 text (see <see cref="Parse(string)"/>) without throwing or allocating.</summary>
    public static bool TryParse(ReadOnlySpan<byte> utf8Text, out ExactDecimal result) => ParseCore(utf8Text, out result) == ParseStatus.Ok;

    /// <summary>As <see cref="TryParse(string?, out ExactDecimal)"/>; <paramref name="provider"/> is ignored.</summary>
    public static bool TryParse([NotNullWhen(true)] string? s, IFormatProvider? provider, out ExactDecimal result) => TryParse(s, out result);

    /// <summary>As <see cref="TryParse(ReadOnlySpan{char}, out ExactDecimal)"/>; <paramref name="provider"/> is ignored.</summary>
    public static bool TryParse(ReadOnlySpan<char> s, IFormatProvider? provider, out ExactDecimal result) => TryParse(s, out result);

    /// <summary>As <see cref="TryParse(ReadOnlySpan{byte}, out ExactDecimal)"/>; <paramref name="provider"/> is ignored.</summary>
    public static bool TryParse(ReadOnlySpan<byte> utf8Text, IFormatProvider? provider, out ExactDecimal result) => TryParse(utf8Text, out result);

    /// <summary>As <see cref="TryParse(string?, out ExactDecimal)"/>; <paramref name="style"/> and <paramref name="provider"/> are ignored.</summary>
    public static bool TryParse([NotNullWhen(true)] string? s, NumberStyles style, IFormatProvider? provider, out ExactDecimal result) => TryParse(s, out result);

    /// <summary>As <see cref="TryParse(ReadOnlySpan{char}, out ExactDecimal)"/>; <paramref name="style"/> and <paramref name="provider"/> are ignored.</summary>
    public static bool TryParse(ReadOnlySpan<char> s, NumberStyles style, IFormatProvider? provider, out ExactDecimal result) => TryParse(s, out result);

    /// <summary>As <see cref="TryParse(ReadOnlySpan{byte}, out ExactDecimal)"/>; <paramref name="style"/> and <paramref name="provider"/> are ignored.</summary>
    public static bool TryParse(ReadOnlySpan<byte> utf8Text, NumberStyles style, IFormatProvider? provider, out ExactDecimal result) => TryParse(utf8Text, out result);

    private static ExactDecimal Throw(ParseStatus status, ExactDecimal result) => status switch
    {
        ParseStatus.Ok => result,
        ParseStatus.Overflow => throw new OverflowException($"An {nameof(ExactDecimal)} has at most {MaxPrecision} digits and {MaxScale} fraction digits."),
        _ => throw new FormatException($"The text is not a canonical {nameof(ExactDecimal)} (for example -12.50)."),
    };

    private static ParseStatus ParseCore<TChar>(ReadOnlySpan<TChar> text, out ExactDecimal result)
        where TChar : unmanaged, IBinaryInteger<TChar>
    {
        result = default;
        int n = text.Length;
        int i = 0;
        bool negative = false;
        if (n > 0 && Code(text[0]) == '-')
        {
            negative = true;
            i = 1;
        }

        if (i == n || !IsDigit(Code(text[i])))
        {
            return ParseStatus.Format;
        }

        UInt128 magnitude = 0;
        int significant = 0;
        bool overflow = false;
        if (Code(text[i]) == '0')
        {
            i++;
            if (i < n && IsDigit(Code(text[i])))
            {
                return ParseStatus.Format; // a leading zero
            }
        }
        else
        {
            while (i < n && IsDigit(Code(text[i])))
            {
                Accumulate(Code(text[i]) - '0', ref magnitude, ref significant, ref overflow);
                i++;
            }
        }

        int scale = 0;
        if (i < n)
        {
            if (Code(text[i]) != '.')
            {
                return ParseStatus.Format;
            }

            i++;
            if (i == n)
            {
                return ParseStatus.Format; // "5."
            }

            for (; i < n; i++)
            {
                int c = Code(text[i]);
                if (!IsDigit(c))
                {
                    return ParseStatus.Format;
                }

                Accumulate(c - '0', ref magnitude, ref significant, ref overflow);
                scale++;
            }
        }

        if (overflow || scale > MaxScale)
        {
            return ParseStatus.Overflow;
        }

        if (negative && magnitude == 0)
        {
            return ParseStatus.Format; // negative zero is never canonical
        }

        Int128 coefficient = (Int128)magnitude;
        result = new ExactDecimal(negative ? -coefficient : coefficient, (byte)scale, true);
        return ParseStatus.Ok;
    }

    private static void Accumulate(int digit, ref UInt128 magnitude, ref int significant, ref bool overflow)
    {
        if (magnitude == 0 && digit == 0)
        {
            return; // a zero before the first significant digit (0.05)
        }

        significant++;
        if (significant > MaxPrecision)
        {
            overflow = true;
            return;
        }

        magnitude = (magnitude * 10) + (uint)digit;
    }

    private static int Code<TChar>(TChar c)
        where TChar : unmanaged, IBinaryInteger<TChar> => int.CreateTruncating(c);

    private static bool IsDigit(int c) => (uint)(c - '0') <= 9;

    private bool TryFormatCore<TChar>(Span<TChar> destination, out int written)
        where TChar : unmanaged, IBinaryInteger<TChar>
    {
        bool negative = _coefficient < 0;
        UInt128 magnitude = negative ? (UInt128)(-_coefficient) : (UInt128)_coefficient;

        // Digits, least significant first.
        Span<byte> digits = stackalloc byte[MaxPrecision + 1];
        int count = 0;
        do
        {
            digits[count++] = (byte)(uint)(magnitude % 10);
            magnitude /= 10;
        }
        while (magnitude != 0);

        int scale = _scale;
        int integerDigits = Math.Max(1, count - scale);
        int length = (negative ? 1 : 0) + integerDigits + (scale > 0 ? 1 + scale : 0);
        if (destination.Length < length)
        {
            written = 0;
            return false;
        }

        int p = 0;
        if (negative)
        {
            destination[p++] = TChar.CreateTruncating('-');
        }

        for (int k = integerDigits + scale - 1; k >= 0; k--)
        {
            destination[p++] = TChar.CreateTruncating('0' + (k < count ? digits[k] : 0));
            if (k == scale && scale > 0)
            {
                destination[p++] = TChar.CreateTruncating('.');
            }
        }

        written = p;
        return true;
    }

    private static void ValidateFormat(ReadOnlySpan<char> format)
    {
        if (!format.IsEmpty)
        {
            throw new FormatException($"{nameof(ExactDecimal)} has one format, its canonical text; pass a null or empty format.");
        }
    }
}
