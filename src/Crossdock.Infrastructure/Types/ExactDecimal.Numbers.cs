using System.Diagnostics.CodeAnalysis;
using System.Numerics;

namespace Crossdock.Infrastructure.Types;

// .NET generic math (https://learn.microsoft.com/en-us/dotnet/standard/generic-math): INumber<T> and the
// interfaces it requires, ISignedNumber<T> and IMinMaxValue<T>.
public readonly partial struct ExactDecimal :
    INumber<ExactDecimal>,
    ISignedNumber<ExactDecimal>,
    IMinMaxValue<ExactDecimal>,
    IUtf8SpanFormattable,
    IUtf8SpanParsable<ExactDecimal>,
    ISpanFormattable,
    ISpanParsable<ExactDecimal>,
    IComparable,
    IComparable<ExactDecimal>,
    IEquatable<ExactDecimal>
{
    private enum ConversionMode : byte
    {
        Checked,
        Saturating,
        Truncating,
    }

    /// <summary>10: the value is a coefficient times a power of ten.</summary>
    public static int Radix => 10;

    /// <summary>0, at scale 0.</summary>
    public static ExactDecimal AdditiveIdentity => Zero;

    /// <summary>1, at scale 0.</summary>
    public static ExactDecimal MultiplicativeIdentity => One;

    /// <summary>The value without its sign, at the same scale.</summary>
    public static ExactDecimal Abs(ExactDecimal value) => value._coefficient < 0 ? -value : value;

    /// <summary>
    /// Always true: every (coefficient, scale) pair in range is its own encoding. 1.0 and 1.00 are equal values with
    /// different scales, and both are canonical, because the scale belongs to the column (<c>DECIMAL(p, s)</c>).
    /// </summary>
    public static bool IsCanonical(ExactDecimal value) => true;

    /// <summary>False: an exact decimal is a real number.</summary>
    public static bool IsComplexNumber(ExactDecimal value) => false;

    /// <summary>True when the value is an integer and even.</summary>
    public static bool IsEvenInteger(ExactDecimal value) => IsInteger(value) && ((value._coefficient / Pow10Table[value._scale]) & 1) == 0;

    /// <summary>True when the value is an integer and odd.</summary>
    public static bool IsOddInteger(ExactDecimal value) => IsInteger(value) && ((value._coefficient / Pow10Table[value._scale]) & 1) != 0;

    /// <summary>True: every value is finite.</summary>
    public static bool IsFinite(ExactDecimal value) => true;

    /// <summary>False: there are no imaginary values.</summary>
    public static bool IsImaginaryNumber(ExactDecimal value) => false;

    /// <summary>False: there are no infinities.</summary>
    public static bool IsInfinity(ExactDecimal value) => false;

    /// <summary>True when the value has no non-zero fraction digit (2.00 is an integer).</summary>
    public static bool IsInteger(ExactDecimal value) => value._coefficient % Pow10Table[value._scale] == 0;

    /// <summary>False: there is no NaN.</summary>
    public static bool IsNaN(ExactDecimal value) => false;

    /// <summary>True when the value is below zero. There is no negative zero.</summary>
    public static bool IsNegative(ExactDecimal value) => value._coefficient < 0;

    /// <summary>False: there are no infinities.</summary>
    public static bool IsNegativeInfinity(ExactDecimal value) => false;

    /// <summary>True when the value is not zero, as for <see cref="decimal"/>.</summary>
    public static bool IsNormal(ExactDecimal value) => value._coefficient != 0;

    /// <summary>True when the value is zero or above (zero has no sign).</summary>
    public static bool IsPositive(ExactDecimal value) => value._coefficient >= 0;

    /// <summary>False: there are no infinities.</summary>
    public static bool IsPositiveInfinity(ExactDecimal value) => false;

    /// <summary>True: every value is a real number.</summary>
    public static bool IsRealNumber(ExactDecimal value) => true;

    /// <summary>False: there are no subnormal values.</summary>
    public static bool IsSubnormal(ExactDecimal value) => false;

    /// <summary>True when the value is zero, at any scale.</summary>
    public static bool IsZero(ExactDecimal value) => value._coefficient == 0;

    /// <summary>The larger value; when they are equal, <paramref name="x"/> (so its scale is kept).</summary>
    public static ExactDecimal Max(ExactDecimal x, ExactDecimal y) => Compare(x, y) >= 0 ? x : y;

    /// <summary>The smaller value; when they are equal, <paramref name="x"/> (so its scale is kept).</summary>
    public static ExactDecimal Min(ExactDecimal x, ExactDecimal y) => Compare(x, y) <= 0 ? x : y;

    /// <summary>Same as <see cref="Max"/>: there is no NaN.</summary>
    public static ExactDecimal MaxNumber(ExactDecimal x, ExactDecimal y) => Max(x, y);

    /// <summary>Same as <see cref="Min"/>: there is no NaN.</summary>
    public static ExactDecimal MinNumber(ExactDecimal x, ExactDecimal y) => Min(x, y);

    /// <summary>
    /// The value with the larger magnitude. When the magnitudes are equal: the positive one if the signs differ,
    /// else <paramref name="x"/>.
    /// </summary>
    public static ExactDecimal MaxMagnitude(ExactDecimal x, ExactDecimal y)
    {
        int c = Compare(Abs(x), Abs(y));
        return c > 0 ? x : c < 0 ? y : IsNegative(x) ? y : x;
    }

    /// <summary>
    /// The value with the smaller magnitude. When the magnitudes are equal: the negative one if the signs differ,
    /// else <paramref name="x"/>.
    /// </summary>
    public static ExactDecimal MinMagnitude(ExactDecimal x, ExactDecimal y)
    {
        int c = Compare(Abs(x), Abs(y));
        return c < 0 ? x : c > 0 ? y : IsNegative(y) ? y : x;
    }

    /// <summary>Same as <see cref="MaxMagnitude"/>: there is no NaN.</summary>
    public static ExactDecimal MaxMagnitudeNumber(ExactDecimal x, ExactDecimal y) => MaxMagnitude(x, y);

    /// <summary>Same as <see cref="MinMagnitude"/>: there is no NaN.</summary>
    public static ExactDecimal MinMagnitudeNumber(ExactDecimal x, ExactDecimal y) => MinMagnitude(x, y);

    /// <summary><paramref name="value"/> limited to [<paramref name="min"/>, <paramref name="max"/>]; a value inside keeps its scale.</summary>
    /// <exception cref="ArgumentException"><paramref name="min"/> is greater than <paramref name="max"/>.</exception>
    public static ExactDecimal Clamp(ExactDecimal value, ExactDecimal min, ExactDecimal max)
    {
        if (min > max)
        {
            throw new ArgumentException($"{nameof(min)} must not be greater than {nameof(max)}.", nameof(min));
        }

        return value < min ? min : value > max ? max : value;
    }

    /// <summary>The magnitude of <paramref name="value"/> with the sign of <paramref name="sign"/> (zero counts as positive).</summary>
    public static ExactDecimal CopySign(ExactDecimal value, ExactDecimal sign) => IsNegative(sign) ? -Abs(value) : Abs(value);

    /// <summary>−1, 0 or 1.</summary>
    public static int Sign(ExactDecimal value) => Int128.Sign(value._coefficient);

    /// <summary>
    /// The value exactly, at the same scale. <see cref="decimal"/> holds a 96-bit integer and a scale 0 to 28
    /// (https://learn.microsoft.com/en-us/dotnet/api/system.decimal), which every <see cref="decimal"/> fits.
    /// </summary>
    public static explicit operator ExactDecimal(decimal value)
    {
        Span<int> bits = stackalloc int[4];
        decimal.GetBits(value, bits); // layout: https://learn.microsoft.com/en-us/dotnet/api/system.decimal.getbits
        UInt128 magnitude = ((UInt128)(uint)bits[2] << 64) | ((UInt128)(uint)bits[1] << 32) | (uint)bits[0];
        int scale = (bits[3] >> 16) & 0xFF;
        Int128 coefficient = (Int128)magnitude;
        return new ExactDecimal(bits[3] < 0 ? -coefficient : coefficient, (byte)scale, true);
    }

    /// <summary>
    /// The value exactly, as a <see cref="decimal"/> (96-bit integer, scale 0 to 28:
    /// https://learn.microsoft.com/en-us/dotnet/api/system.decimal). Trailing zero fraction digits are dropped only
    /// as far as needed to fit.
    /// </summary>
    /// <exception cref="OverflowException">The value has no exact <see cref="decimal"/> form (too large, or too many fraction digits).</exception>
    public static explicit operator decimal(ExactDecimal value)
    {
        if (!TryToDecimal(value, MidpointRounding.ToEven, exact: true, out decimal result))
        {
            throw new OverflowException($"{value} has no exact {nameof(Decimal)} form.");
        }

        return result;
    }

    // Exact: drop trailing zeros only. Otherwise: round with mode to the largest scale that fits, clamping when even
    // scale 0 does not fit.
    private static bool TryToDecimal(ExactDecimal value, MidpointRounding mode, bool exact, out decimal result)
    {
        bool negative = value._coefficient < 0;
        UInt128 magnitude = negative ? (UInt128)(-value._coefficient) : (UInt128)value._coefficient;
        int scale = value._scale;
        while ((scale > 28 || magnitude > DecimalMaxMagnitude) && scale > 0 && magnitude % 10 == 0)
        {
            magnitude /= 10;
            scale--;
        }

        if (scale > 28 || magnitude > DecimalMaxMagnitude)
        {
            if (exact)
            {
                result = default;
                return false;
            }

            for (scale = Math.Min((int)value._scale, 28); ; scale--)
            {
                BigInteger q = BigInteger.Abs(RoundDiv(value._coefficient, Pow10Table[value._scale - scale], mode));
                if (q <= DecimalMaxMagnitude)
                {
                    magnitude = (UInt128)q;
                    break;
                }

                if (scale == 0)
                {
                    result = negative ? decimal.MinValue : decimal.MaxValue;
                    return true;
                }
            }
        }

        result = new decimal((int)(uint)magnitude, (int)(uint)(magnitude >> 32), (int)(uint)(magnitude >> 64), negative, (byte)scale);
        return true;
    }

    /// <summary>
    /// <paramref name="value"/> converted exactly, or an <see cref="OverflowException"/>. Integers and
    /// <see cref="decimal"/> always convert exactly when in range. A <see cref="double"/>, <see cref="float"/> or
    /// <see cref="Half"/> converts exactly when its binary value has at most 38 digits at a scale of at most 38
    /// (0.5 does; 0.1, whose binary value has 55 significant digits, does not); NaN and infinities throw.
    /// </summary>
    /// <exception cref="OverflowException">The value has no exact <see cref="ExactDecimal"/> form.</exception>
    /// <exception cref="NotSupportedException"><typeparamref name="TOther"/> is not a supported type.</exception>
    public static ExactDecimal CreateChecked<TOther>(TOther value)
        where TOther : INumberBase<TOther> => Create(value, ConversionMode.Checked);

    /// <summary>
    /// <paramref name="value"/> converted, clamping to <see cref="MinValue"/> or <see cref="MaxValue"/> when out of
    /// range. A binary float that needs more digits is rounded to nearest, halves to even, at the largest scale that
    /// fits; NaN gives 0.
    /// </summary>
    /// <exception cref="NotSupportedException"><typeparamref name="TOther"/> is not a supported type.</exception>
    public static ExactDecimal CreateSaturating<TOther>(TOther value)
        where TOther : INumberBase<TOther> => Create(value, ConversionMode.Saturating);

    /// <summary>
    /// <paramref name="value"/> converted, clamping to <see cref="MinValue"/> or <see cref="MaxValue"/> when out of
    /// range. A binary float that needs more digits is rounded toward zero at the largest scale that fits; NaN gives 0.
    /// </summary>
    /// <exception cref="NotSupportedException"><typeparamref name="TOther"/> is not a supported type.</exception>
    public static ExactDecimal CreateTruncating<TOther>(TOther value)
        where TOther : INumberBase<TOther> => Create(value, ConversionMode.Truncating);

    private static ExactDecimal Create<TOther>(TOther value, ConversionMode mode)
        where TOther : INumberBase<TOther>
    {
        if (typeof(TOther) == typeof(ExactDecimal))
        {
            return (ExactDecimal)(object)value;
        }

        ExactDecimal result;
        bool converted = TryConvertFrom(value, mode, out result) || mode switch
        {
            ConversionMode.Checked => TOther.TryConvertToChecked(value, out result!),
            ConversionMode.Saturating => TOther.TryConvertToSaturating(value, out result!),
            _ => TOther.TryConvertToTruncating(value, out result!),
        };
        if (!converted)
        {
            throw new NotSupportedException($"No conversion from {typeof(TOther)} to {nameof(ExactDecimal)}.");
        }

        return result;
    }

    /// <inheritdoc/>
    static bool INumberBase<ExactDecimal>.TryConvertFromChecked<TOther>(TOther value, out ExactDecimal result) =>
        TryConvertFrom(value, ConversionMode.Checked, out result);

    /// <inheritdoc/>
    static bool INumberBase<ExactDecimal>.TryConvertFromSaturating<TOther>(TOther value, out ExactDecimal result) =>
        TryConvertFrom(value, ConversionMode.Saturating, out result);

    /// <inheritdoc/>
    static bool INumberBase<ExactDecimal>.TryConvertFromTruncating<TOther>(TOther value, out ExactDecimal result) =>
        TryConvertFrom(value, ConversionMode.Truncating, out result);

    /// <inheritdoc/>
    static bool INumberBase<ExactDecimal>.TryConvertToChecked<TOther>(ExactDecimal value, [MaybeNullWhen(false)] out TOther result) =>
        TryConvertTo(value, ConversionMode.Checked, out result);

    /// <inheritdoc/>
    static bool INumberBase<ExactDecimal>.TryConvertToSaturating<TOther>(ExactDecimal value, [MaybeNullWhen(false)] out TOther result) =>
        TryConvertTo(value, ConversionMode.Saturating, out result);

    /// <inheritdoc/>
    static bool INumberBase<ExactDecimal>.TryConvertToTruncating<TOther>(ExactDecimal value, [MaybeNullWhen(false)] out TOther result) =>
        TryConvertTo(value, ConversionMode.Truncating, out result);

    private static bool IsBclInteger<TOther>() =>
        typeof(TOther) == typeof(byte) || typeof(TOther) == typeof(sbyte) || typeof(TOther) == typeof(short)
        || typeof(TOther) == typeof(ushort) || typeof(TOther) == typeof(int) || typeof(TOther) == typeof(uint)
        || typeof(TOther) == typeof(long) || typeof(TOther) == typeof(ulong) || typeof(TOther) == typeof(nint)
        || typeof(TOther) == typeof(nuint) || typeof(TOther) == typeof(Int128) || typeof(TOther) == typeof(UInt128)
        || typeof(TOther) == typeof(BigInteger);

    // From another number. Integers and decimal convert exactly. A binary float converts exactly when its value has
    // at most 38 digits at a scale of at most 38; otherwise Checked throws, Saturating rounds to nearest (halves to
    // even) and Truncating rounds toward zero, at the largest scale that fits. Out of range: Checked throws, the
    // others clamp to MinValue or MaxValue; NaN gives 0.
    private static bool TryConvertFrom<TOther>(TOther value, ConversionMode mode, out ExactDecimal result)
        where TOther : INumberBase<TOther>
    {
        if (IsBclInteger<TOther>())
        {
            result = FromInteger(BigInteger.CreateTruncating(value), mode);
            return true;
        }

        if (typeof(TOther) == typeof(decimal))
        {
            result = (ExactDecimal)(decimal)(object)value;
            return true;
        }

        if (typeof(TOther) == typeof(double))
        {
            result = FromDouble((double)(object)value, mode);
            return true;
        }

        if (typeof(TOther) == typeof(float))
        {
            result = FromDouble((float)(object)value, mode);
            return true;
        }

        if (typeof(TOther) == typeof(Half))
        {
            result = FromDouble((double)(Half)(object)value, mode);
            return true;
        }

        result = default;
        return false;
    }

    private static ExactDecimal FromInteger(BigInteger value, ConversionMode mode)
    {
        if (BigInteger.Abs(value) <= BigMaxCoefficient)
        {
            return new ExactDecimal((Int128)value, 0, true);
        }

        if (mode == ConversionMode.Checked)
        {
            throw new OverflowException($"{value} has more than {MaxPrecision} digits.");
        }

        return value.Sign < 0 ? MinValue : MaxValue;
    }

    private static ExactDecimal FromDouble(double value, ConversionMode mode)
    {
        if (!double.IsFinite(value))
        {
            if (mode == ConversionMode.Checked)
            {
                throw new OverflowException($"{value} has no {nameof(ExactDecimal)} form.");
            }

            return double.IsNaN(value) ? Zero : value > 0 ? MaxValue : MinValue;
        }

        if (value == 0)
        {
            return Zero;
        }

        // IEEE 754 binary64: 1 sign bit, 11 exponent bits (bias 1023), 52 fraction bits; subnormals have exponent
        // field 0 and value fraction × 2^−1074 (https://learn.microsoft.com/en-us/dotnet/api/system.double).
        long bits = BitConverter.DoubleToInt64Bits(value);
        int exponentField = (int)((bits >> 52) & 0x7FF);
        long significand = bits & 0xF_FFFF_FFFF_FFFFL;
        int exponent;
        if (exponentField == 0)
        {
            exponent = -1074;
        }
        else
        {
            significand |= 1L << 52;
            exponent = exponentField - 1075;
        }

        while ((significand & 1) == 0 && exponent < 0)
        {
            significand >>= 1;
            exponent++;
        }

        BigInteger m = value < 0 ? -(BigInteger)significand : significand;
        if (exponent >= 0)
        {
            return FromInteger(m << exponent, mode);
        }

        // value = m / 2^k = m × 5^k / 10^k, exact at scale k (m is odd, so no shorter scale exists).
        int k = -exponent;
        if (k <= MaxScale && TryFromBig(m * BigInteger.Pow(5, k), k, out ExactDecimal exact))
        {
            return exact;
        }

        if (mode == ConversionMode.Checked)
        {
            throw new OverflowException($"{value:R} needs more than {MaxPrecision} digits or a scale above {MaxScale} to be exact.");
        }

        MidpointRounding rounding = mode == ConversionMode.Saturating ? MidpointRounding.ToEven : MidpointRounding.ToZero;
        BigInteger den = BigInteger.One << k;
        for (int s = Math.Min(k, MaxScale); ; s--)
        {
            // |value| < 2^53 < 10^38 here, so s = 0 always fits.
            if (TryFromBig(RoundDiv(m * BigInteger.Pow(10, s), den, rounding), s, out ExactDecimal rounded))
            {
                return rounded;
            }
        }
    }

    // To another number. Integers: the integer part (rounded toward zero, as .NET's decimal-to-integer conversions do:
    // https://learn.microsoft.com/en-us/dotnet/csharp/language-reference/builtin-types/numeric-conversions#explicit-numeric-conversions);
    // out of range, Checked throws and the others clamp. decimal: exact, else Checked throws, Saturating rounds to
    // nearest and Truncating toward zero. double, float, Half: correctly rounded to nearest, halves to even, in
    // every mode (overflow gives an infinity, as IEEE 754 rounding does).
    private static bool TryConvertTo<TOther>(ExactDecimal value, ConversionMode mode, [MaybeNullWhen(false)] out TOther result)
        where TOther : INumberBase<TOther>
    {
        if (IsBclInteger<TOther>())
        {
            Int128 integer = value._coefficient / Pow10Table[value._scale];
            result = mode == ConversionMode.Checked ? TOther.CreateChecked(integer) : TOther.CreateSaturating(integer);
            return true;
        }

        if (typeof(TOther) == typeof(decimal))
        {
            if (mode == ConversionMode.Checked)
            {
                result = (TOther)(object)(decimal)value;
                return true;
            }

            MidpointRounding rounding = mode == ConversionMode.Saturating ? MidpointRounding.ToEven : MidpointRounding.ToZero;
            TryToDecimal(value, rounding, exact: false, out decimal d);
            result = (TOther)(object)d;
            return true;
        }

        if (typeof(TOther) == typeof(double))
        {
            result = (TOther)(object)ToBinaryFloat(value, 53, -1022, 1023);
            return true;
        }

        if (typeof(TOther) == typeof(float))
        {
            result = (TOther)(object)(float)ToBinaryFloat(value, 24, -126, 127);
            return true;
        }

        if (typeof(TOther) == typeof(Half))
        {
            result = (TOther)(object)(Half)ToBinaryFloat(value, 11, -14, 15);
            return true;
        }

        result = default;
        return false;
    }

    // The value rounded once, to nearest with ties to even, to a binary format with `precision` significand bits and
    // exponents emin..emax (IEEE 754-2019, Table 3.5: binary16 11/−14/15, binary32 24/−126/127, binary64 53/−1022/1023).
    // The result is returned as a double that holds it exactly (every binary16 and binary32 value is a binary64 value),
    // so the caller's narrowing cast is exact.
    private static double ToBinaryFloat(ExactDecimal value, int precision, int emin, int emax)
    {
        if (value._coefficient == 0)
        {
            return 0.0;
        }

        BigInteger num = BigInteger.Abs((BigInteger)value._coefficient);
        BigInteger den = BigInteger.Pow(10, value._scale);

        // e = floor(log2(num / den)).
        int e = (int)(num.GetBitLength() - den.GetBitLength());
        if ((e >= 0 ? num : num << -e) < (e >= 0 ? den << e : den))
        {
            e--;
        }

        int quantum = Math.Max(e, emin) - (precision - 1);
        BigInteger m = quantum >= 0
            ? RoundDiv(num, den << quantum, MidpointRounding.ToEven)
            : RoundDiv(num << -quantum, den, MidpointRounding.ToEven);

        // m ≤ 2^precision ≤ 2^53 is exact in a double, and so is m × 2^quantum unless it overflows the format.
        double magnitude = Math.ScaleB((double)m, quantum);
        if (magnitude >= Math.ScaleB(1.0, emax + 1))
        {
            magnitude = double.PositiveInfinity;
        }

        return value._coefficient < 0 ? -magnitude : magnitude;
    }
}
