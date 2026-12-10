using System.Globalization;
using System.Numerics;
using System.Text;

namespace Crossdock.Infrastructure.Types;

/// <summary>
/// Canonical text of IEEE 754 binary data (wiki CrossDB-Storage-Format, "Canonical text"): <c>NaN</c>, <c>Infinity</c>,
/// <c>-Infinity</c>, <c>-0</c>, or the shortest decimal that reads back to the same datum under roundTiesToEven, written
/// <c>d.ddde±x</c> when the decimal exponent x is below −5 or above 20 and plainly otherwise. The shortest digits are
/// generated with the free-format algorithm of R. G. Burger and R. K. Dybvig, "Printing Floating-Point Numbers Quickly and
/// Accurately", PLDI 1996 (exact integer arithmetic); when two shortest candidates are equally near, the one with the
/// even last digit is written. Decimal input is converted with exact integer arithmetic and correctly rounded
/// (IEEE 754-2019, 5.12.2); hexadecimal-significand input and output follow IEEE 754-2019, 5.12.3.
/// </summary>
internal static class BinaryFloatText
{
    private const double Log10Of2 = 0.30102999566398119521373889472449;

    /// <summary>The canonical text of a datum.</summary>
    public static string Format(BinaryFloatFormat format, BigInteger bits)
    {
        FloatParts x = format.Unpack(bits);
        switch (x.Class)
        {
            case FloatClass.NaN:
                return "NaN";
            case FloatClass.Infinity:
                return x.Negative ? "-Infinity" : "Infinity";
            case FloatClass.Zero:
                return x.Negative ? "-0" : "0";
        }

        (string digits, long exponent) = ShortestDigits(format, x);
        var text = new StringBuilder(digits.Length + 32);
        if (x.Negative)
        {
            text.Append('-');
        }

        if (exponent < -5 || exponent > 20)
        {
            text.Append(digits[0]);
            if (digits.Length > 1)
            {
                text.Append('.').Append(digits, 1, digits.Length - 1);
            }

            text.Append('e').Append(exponent < 0 ? '-' : '+').Append(Math.Abs(exponent).ToString(CultureInfo.InvariantCulture));
        }
        else if (exponent >= 0)
        {
            int integerDigits = (int)exponent + 1;
            if (digits.Length <= integerDigits)
            {
                text.Append(digits).Append('0', integerDigits - digits.Length);
            }
            else
            {
                text.Append(digits, 0, integerDigits).Append('.').Append(digits, integerDigits, digits.Length - integerDigits);
            }
        }
        else
        {
            text.Append("0.").Append('0', (int)(-exponent - 1)).Append(digits);
        }

        return text.ToString();
    }

    /// <summary>
    /// The shortest decimal digits d1…dn (no leading or trailing zero) and the exponent x such that the datum reads back from
    /// d1.d2…dn × 10^x under roundTiesToEven, nearest to the datum among such strings (Burger and Dybvig 1996, free-format).
    /// </summary>
    public static (string Digits, long Exponent) ShortestDigits(BinaryFloatFormat format, FloatParts x)
    {
        BigInteger f = x.Significand;
        long e = x.Exponent;
        bool inclusive = f.IsEven;
        BigInteger lowestNormalSignificand = BigInteger.One << format.FractionBits;
        BigInteger r;
        BigInteger s;
        BigInteger mPlus;
        BigInteger mMinus;
        if (e >= 0)
        {
            BigInteger be = BigInteger.One << (int)e;
            if (f != lowestNormalSignificand)
            {
                r = f * be * 2;
                s = 2;
                mPlus = be;
                mMinus = be;
            }
            else
            {
                r = f * be * 4;
                s = 4;
                mPlus = be * 2;
                mMinus = be;
            }
        }
        else if (e == format.MinQuantumExponent || f != lowestNormalSignificand)
        {
            r = f * 2;
            s = BigInteger.One << (int)(1 - e);
            mPlus = BigInteger.One;
            mMinus = BigInteger.One;
        }
        else
        {
            r = f * 4;
            s = BigInteger.One << (int)(2 - e);
            mPlus = 2;
            mMinus = BigInteger.One;
        }

        // k such that 10^(k−1) ≤ high < 10^k; start from an underestimate and step up.
        long k = (long)Math.Floor((e + f.GetBitLength() - 1) * Log10Of2) - 1;
        if (k >= 0)
        {
            s *= BigInteger.Pow(10, (int)k);
        }
        else
        {
            BigInteger scale = BigInteger.Pow(10, (int)-k);
            r *= scale;
            mPlus *= scale;
            mMinus *= scale;
        }

        while (inclusive ? r + mPlus >= s : r + mPlus > s)
        {
            s *= 10;
            k++;
        }

        var digits = new StringBuilder();
        while (true)
        {
            r *= 10;
            mPlus *= 10;
            mMinus *= 10;
            int d = (int)BigInteger.DivRem(r, s, out r);
            bool low = inclusive ? r <= mMinus : r < mMinus;
            bool high = inclusive ? r + mPlus >= s : r + mPlus > s;
            if (!low && !high)
            {
                digits.Append((char)('0' + d));
                continue;
            }

            if (low && high)
            {
                int c = (r * 2).CompareTo(s);
                if (c > 0 || (c == 0 && (d & 1) == 1))
                {
                    d++;
                }
            }
            else if (high)
            {
                d++;
            }

            digits.Append((char)('0' + d));
            break;
        }

        return (digits.ToString().TrimEnd('0'), k - 1);
    }

    /// <summary>
    /// The hexadecimal-significand text (IEEE 754-2019, 5.12.3) of a datum: <c>[-]0x1.hhhp±d</c> for finite non-zero data
    /// (normalized, trailing zero digits removed, as <c>0x1.8p+1</c> for 3), <c>[-]0x0p+0</c> for zeros and
    /// <c>[-]Infinity</c>. A NaN is written <c>[-]NaN(0xhhh)</c>, or <c>[-]sNaN(0xhhh)</c> when signaling, where hhh is
    /// the trailing significand without the quiet bit; the default NaN is <c>NaN</c>.
    /// </summary>
    public static string FormatHex(BinaryFloatFormat format, BigInteger bits)
    {
        FloatParts x = format.Unpack(bits);
        string sign = x.Negative ? "-" : string.Empty;
        switch (x.Class)
        {
            case FloatClass.NaN:
                if (bits == format.DefaultNaN)
                {
                    return "NaN";
                }

                BigInteger payload = format.Fraction(bits) & ~format.QuietBit & format.FractionMask;
                string kind = format.IsSignalingNaN(bits) ? "sNaN" : "NaN";
                return $"{sign}{kind}(0x{ToHex(payload)})";
            case FloatClass.Infinity:
                return sign + "Infinity";
            case FloatClass.Zero:
                return sign + "0x0p+0";
        }

        long bitLength = x.Significand.GetBitLength();
        long exponent = x.Exponent + bitLength - 1;
        BigInteger fraction = x.Significand - (BigInteger.One << (int)(bitLength - 1));
        int fractionBits = (int)(bitLength - 1);
        int padding = (4 - (fractionBits % 4)) % 4;
        fraction <<= padding;
        int nibbles = (fractionBits + padding) / 4;
        string hex = nibbles == 0 ? string.Empty : ToHex(fraction).PadLeft(nibbles, '0').TrimEnd('0');
        string expText = (exponent < 0 ? "-" : "+") + Math.Abs(exponent).ToString(CultureInfo.InvariantCulture);
        return hex.Length == 0 ? $"{sign}0x1p{expText}" : $"{sign}0x1.{hex}p{expText}";
    }

    private static string ToHex(BigInteger value)
    {
        if (value.IsZero)
        {
            return "0";
        }

        string hex = value.ToString("x", CultureInfo.InvariantCulture).TrimStart('0');
        return hex.Length == 0 ? "0" : hex;
    }

    /// <summary>
    /// Parses <c>NaN</c>, <c>Infinity</c>, <c>-Infinity</c>, a decimal number (an optional <c>-</c> or <c>+</c>, then CrossQL's
    /// numeric literal: <c>DIGITS ('.' DIGITS?)? | '.' DIGITS</c>, then optionally <c>[Ee] [+-]? DIGITS</c>), a
    /// hexadecimal-significand number (an optional <c>-</c> or <c>+</c>, <c>0x</c> or <c>0X</c>, hex digits with an optional point,
    /// then <c>p</c> or <c>P</c> and a signed or unsigned decimal exponent) or the NaN forms of <see cref="FormatHex"/>.
    /// The result is correctly rounded in <paramref name="mode"/>. No whitespace; a <c>+</c> sign only before a number.
    /// </summary>
    public static bool TryParse(BinaryFloatFormat format, ReadOnlySpan<char> text, MidpointRounding mode, out BigInteger bits)
    {
        bits = BigInteger.Zero;
        if (text.IsEmpty)
        {
            return false;
        }

        if (text.SequenceEqual("NaN"))
        {
            bits = format.DefaultNaN;
            return true;
        }

        if (text.SequenceEqual("Infinity"))
        {
            bits = format.PositiveInfinity;
            return true;
        }

        if (text.SequenceEqual("-Infinity"))
        {
            bits = format.NegativeInfinity;
            return true;
        }

        bool negative = text[0] == '-';
        bool positive = text[0] == '+';
        ReadOnlySpan<char> body = negative || positive ? text[1..] : text;
        if (body.StartsWith("NaN(") || body.StartsWith("sNaN("))
        {
            if (positive)
            {
                return false;
            }

            return TryParseNaN(format, negative, body, out bits);
        }

        if (body.Length >= 2 && body[0] == '0' && (body[1] == 'x' || body[1] == 'X'))
        {
            return TryParseHex(format, negative, body[2..], mode, out bits);
        }

        return TryParseDecimal(format, negative, body, mode, out bits);
    }

    private static bool TryParseNaN(BinaryFloatFormat format, bool negative, ReadOnlySpan<char> body, out BigInteger bits)
    {
        bits = BigInteger.Zero;
        bool signaling = body[0] == 's';
        ReadOnlySpan<char> inner = body[(signaling ? 5 : 4)..];
        if (inner.Length < 4 || inner[^1] != ')' || inner[0] != '0' || inner[1] != 'x')
        {
            return false;
        }

        ReadOnlySpan<char> hex = inner[2..^1];
        if (!TryReadHexDigits(hex, out BigInteger payload))
        {
            return false;
        }

        if (payload > (format.FractionMask >> 1) || (signaling && payload.IsZero))
        {
            return false;
        }

        BigInteger fraction = signaling ? payload : payload | format.QuietBit;
        bits = format.Pack(negative, format.MaxBiasedExponent, fraction);
        return true;
    }

    private static bool TryReadHexDigits(ReadOnlySpan<char> hex, out BigInteger value)
    {
        value = BigInteger.Zero;
        if (hex.IsEmpty)
        {
            return false;
        }

        foreach (char c in hex)
        {
            int digit = HexDigit(c);
            if (digit < 0)
            {
                return false;
            }

            value = (value << 4) | digit;
        }

        return true;
    }

    private static int HexDigit(char c) => c switch
    {
        >= '0' and <= '9' => c - '0',
        >= 'a' and <= 'f' => c - 'a' + 10,
        >= 'A' and <= 'F' => c - 'A' + 10,
        _ => -1,
    };

    private static bool TryParseHex(BinaryFloatFormat format, bool negative, ReadOnlySpan<char> body, MidpointRounding mode, out BigInteger bits)
    {
        bits = BigInteger.Zero;
        BigInteger significand = BigInteger.Zero;
        int i = 0;
        int intDigits = 0;
        int fracDigits = 0;
        while (i < body.Length && HexDigit(body[i]) >= 0)
        {
            significand = (significand << 4) | HexDigit(body[i]);
            i++;
            intDigits++;
        }

        if (i < body.Length && body[i] == '.')
        {
            i++;
            while (i < body.Length && HexDigit(body[i]) >= 0)
            {
                significand = (significand << 4) | HexDigit(body[i]);
                i++;
                fracDigits++;
            }
        }

        if (intDigits + fracDigits == 0 || i >= body.Length || (body[i] != 'p' && body[i] != 'P'))
        {
            return false;
        }

        if (!TryReadExponent(body[(i + 1)..], out long exponent))
        {
            return false;
        }

        long binaryExponent = exponent - (4L * fracDigits);
        bits = RoundScaled(format, negative, significand, binaryExponent, mode);
        return true;
    }

    /// <summary>Rounds <c>significand × 2^exponent</c>, settling exponents far outside the format without big shifts.</summary>
    private static BigInteger RoundScaled(BinaryFloatFormat format, bool negative, BigInteger significand, long exponent, MidpointRounding mode)
    {
        if (significand.IsZero)
        {
            return format.Zero(negative);
        }

        long top = exponent + significand.GetBitLength() - 1;
        if (top > format.MaxExponent + 1)
        {
            return format.Overflow(negative, mode);
        }

        if (top < format.MinQuantumExponent - 2)
        {
            return format.Round(negative, BigInteger.Zero, format.MinQuantumExponent - 2, true, mode);
        }

        return format.Round(negative, significand, exponent, false, mode);
    }

    /// <summary>Reads <c>[+-]? DIGITS</c>, saturating far outside any format's range.</summary>
    private static bool TryReadExponent(ReadOnlySpan<char> text, out long exponent)
    {
        exponent = 0;
        bool negative = false;
        if (!text.IsEmpty && (text[0] == '+' || text[0] == '-'))
        {
            negative = text[0] == '-';
            text = text[1..];
        }

        if (text.IsEmpty)
        {
            return false;
        }

        foreach (char c in text)
        {
            if (c is < '0' or > '9')
            {
                return false;
            }

            if (exponent < 1_000_000_000_000L)
            {
                exponent = (exponent * 10) + (c - '0');
            }
        }

        if (negative)
        {
            exponent = -exponent;
        }

        return true;
    }

    private static bool TryParseDecimal(BinaryFloatFormat format, bool negative, ReadOnlySpan<char> body, MidpointRounding mode, out BigInteger bits)
    {
        bits = BigInteger.Zero;
        int i = 0;
        int start = 0;
        while (i < body.Length && char.IsAsciiDigit(body[i]))
        {
            i++;
        }

        int intEnd = i;
        int fracStart = i;
        int fracEnd = i;
        if (i < body.Length && body[i] == '.')
        {
            i++;
            fracStart = i;
            while (i < body.Length && char.IsAsciiDigit(body[i]))
            {
                i++;
            }

            fracEnd = i;
        }

        int digitCount = (intEnd - start) + (fracEnd - fracStart);
        if (digitCount == 0)
        {
            return false;
        }

        long exponent = 0;
        if (i < body.Length)
        {
            if (body[i] != 'e' && body[i] != 'E')
            {
                return false;
            }

            if (!TryReadExponent(body[(i + 1)..], out exponent))
            {
                return false;
            }
        }

        // Significant digits, without leading zeros.
        var digits = new StringBuilder(digitCount);
        digits.Append(body[start..intEnd]).Append(body[fracStart..fracEnd]);
        string all = digits.ToString().TrimStart('0');
        long decimalExponent = exponent - (fracEnd - fracStart);
        if (all.Length == 0)
        {
            bits = format.Zero(negative);
            return true;
        }

        // Trailing zeros move into the exponent.
        string trimmed = all.TrimEnd('0');
        decimalExponent += all.Length - trimmed.Length;
        BigInteger value = BigInteger.Parse(trimmed, NumberStyles.None, CultureInfo.InvariantCulture);

        // Values far outside the format are settled without huge powers of ten.
        long magnitude = decimalExponent + trimmed.Length; // value < 10^magnitude, value ≥ 10^(magnitude − 1)
        if (magnitude - 1 > ((format.MaxExponent + 1) * Log10Of2) + 1)
        {
            bits = format.Overflow(negative, mode);
            return true;
        }

        if (magnitude < ((format.MinQuantumExponent - 2) * Log10Of2) - 1)
        {
            bits = format.Round(negative, BigInteger.Zero, format.MinQuantumExponent - 2, true, mode);
            return true;
        }

        bits = decimalExponent >= 0
            ? format.Round(negative, value * BigInteger.Pow(10, (int)decimalExponent), 0, false, mode)
            : format.RoundRational(negative, value, BigInteger.Pow(10, (int)-decimalExponent), 0, mode);
        return true;
    }

    /// <summary>Parses UTF-8 text: every accepted character is ASCII, so a byte outside ASCII is rejected.</summary>
    public static bool TryParse(BinaryFloatFormat format, ReadOnlySpan<byte> utf8Text, MidpointRounding mode, out BigInteger bits)
    {
        Span<char> chars = utf8Text.Length <= 256 ? stackalloc char[utf8Text.Length] : new char[utf8Text.Length];
        for (int i = 0; i < utf8Text.Length; i++)
        {
            if (utf8Text[i] > 0x7F)
            {
                bits = BigInteger.Zero;
                return false;
            }

            chars[i] = (char)utf8Text[i];
        }

        return TryParse(format, chars, mode, out bits);
    }
}
