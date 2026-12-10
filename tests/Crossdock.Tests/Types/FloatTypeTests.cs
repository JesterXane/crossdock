using System.Globalization;
using System.Numerics;
using System.Text;
using Crossdock.Infrastructure.Types;

namespace Crossdock.Tests.Types;

/// <summary>
/// Behaviour shared by <see cref="Float128"/> and <see cref="Float256"/>, checked through .NET generic math so the same
/// tests run on both. Most checks compare against hardware <see cref="double"/>: a double converts exactly into either
/// type, and rounding a binary128 or binary256 result of +, −, ×, ÷ or √ back to binary64 gives the correctly rounded
/// binary64 result because double rounding is innocuous when the wider precision is at least 2p + 2 (S. A. Figueroa,
/// "When is double rounding innocuous?", ACM SIGNUM Newsletter 30(3), 1995): 113 and 237 are both at least 2 × 53 + 2.
/// </summary>
public abstract class FloatTypeTests<T>
    where T : struct, IBinaryFloatingPointIeee754<T>, IMinMaxValue<T>
{
    private const int RandomCount = 20_000;

    protected abstract int Precision { get; }

    /// <summary>How many random bit patterns the text round trip checks; binary256 text near the exponent limits has about 79,000 digits of work, so it gets fewer.</summary>
    protected virtual int TextSampleCount => 3000;

    protected abstract int MaxExponent { get; }

    protected abstract int ExponentByteCount { get; }

    protected abstract T FromDouble(double value);

    protected abstract double ToDouble(T value);

    protected abstract BigInteger ToBits(T value);

    protected abstract T FromBits(BigInteger bits);

    protected abstract T Add(T left, T right, MidpointRounding mode);

    protected abstract T Divide(T left, T right, MidpointRounding mode);

    protected abstract string ToHexString(T value);

    protected abstract decimal ToDecimal(T value);

    protected abstract T FromDecimal(decimal value);

    private int TotalBits => ExponentByteCount == 2 ? 128 : 256;

    private T RandomBits(Random random)
    {
        var bytes = new byte[TotalBits / 8];
        random.NextBytes(bytes);
        if (random.Next(4) == 0)
        {
            // Exponents near the middle of the range, so values interact.
            bytes[^1] = (byte)((bytes[^1] & 0x80) | 0x3F);
        }

        return FromBits(new BigInteger(bytes, isUnsigned: true));
    }

    private static void AssertSameDouble(double expected, double actual, string what)
    {
        if (double.IsNaN(expected))
        {
            Assert.True(double.IsNaN(actual), what);
            return;
        }

        Assert.True(BitConverter.DoubleToUInt64Bits(expected) == BitConverter.DoubleToUInt64Bits(actual), $"{what}: expected {expected:R}, got {actual:R}");
    }

    [Fact]
    public void Arithmetic_on_doubles_rounds_back_to_the_hardware_double_result()
    {
        var random = new Random(40);
        for (int i = 0; i < RandomCount; i++)
        {
            double a = BinaryFloatFormatTests.RandomDouble(random);
            double b = BinaryFloatFormatTests.RandomDouble(random);
            T x = FromDouble(a);
            T y = FromDouble(b);
            AssertSameDouble(a + b, ToDouble(x + y), $"{a:R} + {b:R}");
            AssertSameDouble(a - b, ToDouble(x - y), $"{a:R} - {b:R}");
            AssertSameDouble(a * b, ToDouble(x * y), $"{a:R} * {b:R}");
            AssertSameDouble(a / b, ToDouble(x / y), $"{a:R} / {b:R}");
            AssertSameDouble(a % b, ToDouble(x % y), $"{a:R} % {b:R}");
            AssertSameDouble(Math.Sqrt(a), ToDouble(T.Sqrt(x)), $"sqrt {a:R}");
            AssertSameDouble(Math.IEEERemainder(a, b), ToDouble(T.Ieee754Remainder(x, y)), $"IEEERemainder({a:R}, {b:R})");
            AssertSameDouble(-a, ToDouble(-x), $"-{a:R}");
            AssertSameDouble(Math.Abs(a), ToDouble(T.Abs(x)), $"abs {a:R}");
        }
    }

    [Fact]
    public void Doubles_convert_in_and_out_exactly_with_NaN_payloads()
    {
        // A signaling NaN is quieted on conversion (IEEE 754-2019, 5.4.2 and 6.2): its payload is kept, the quiet bit set.
        var random = new Random(41);
        for (int i = 0; i < RandomCount; i++)
        {
            ulong bits = (ulong)random.NextInt64() ^ ((ulong)random.Next(2) << 63);
            double d = BitConverter.UInt64BitsToDouble(bits);
            ulong expected = double.IsNaN(d) ? bits | 0x0008_0000_0000_0000UL : bits;
            Assert.Equal(expected, BitConverter.DoubleToUInt64Bits(ToDouble(FromDouble(d))));
        }
    }

    [Fact]
    public void Rounding_and_classification_agree_with_double()
    {
        var random = new Random(42);
        for (int i = 0; i < RandomCount; i++)
        {
            double a = random.Next(3) == 0 ? random.Next(-20, 20) * 0.5 : BinaryFloatFormatTests.RandomDouble(random);
            T x = FromDouble(a);
            AssertSameDouble(Math.Floor(a), ToDouble(T.Floor(x)), $"floor {a:R}");
            AssertSameDouble(Math.Ceiling(a), ToDouble(T.Ceiling(x)), $"ceiling {a:R}");
            AssertSameDouble(Math.Truncate(a), ToDouble(T.Truncate(x)), $"truncate {a:R}");
            AssertSameDouble(Math.Round(a), ToDouble(T.Round(x)), $"round {a:R}");
            AssertSameDouble(Math.Round(a, MidpointRounding.AwayFromZero), ToDouble(T.Round(x, MidpointRounding.AwayFromZero)), $"round away {a:R}");
            Assert.Equal(double.IsInteger(a), T.IsInteger(x));
            Assert.Equal(double.IsEvenInteger(a), T.IsEvenInteger(x));
            Assert.Equal(double.IsOddInteger(a), T.IsOddInteger(x));
            Assert.Equal(double.IsNaN(a), T.IsNaN(x));
            Assert.Equal(double.IsFinite(a), T.IsFinite(x));
            Assert.Equal(double.IsInfinity(a), T.IsInfinity(x));
            Assert.Equal(double.IsNegative(a), T.IsNegative(x));
            Assert.Equal(double.IsPositive(a), T.IsPositive(x));
            Assert.Equal(a == 0, T.IsZero(x));
            Assert.Equal(double.IsRealNumber(a), T.IsRealNumber(x));
            Assert.Equal(double.IsPow2(a), T.IsPow2(x));
            if (double.IsFinite(a) && a != 0)
            {
                Assert.Equal(Math.ILogB(a), T.ILogB(x));
                Assert.Equal(Math.Sign(a), T.Sign(x));
            }
        }

        Assert.Equal(int.MinValue, T.ILogB(T.Zero));
        Assert.Equal(int.MaxValue, T.ILogB(T.NaN));
        Assert.Equal(int.MaxValue, T.ILogB(T.PositiveInfinity));
        Assert.Throws<ArithmeticException>(() => T.Sign(T.NaN));
    }

    [Fact]
    public void Min_max_and_magnitude_functions_agree_with_double()
    {
        double[] values = BinaryFloatFormatTests.SpecialDoubles;
        foreach (double a in values)
        {
            foreach (double b in values)
            {
                T x = FromDouble(a);
                T y = FromDouble(b);
                AssertSameDouble(double.Max(a, b), ToDouble(T.Max(x, y)), $"Max({a}, {b})");
                AssertSameDouble(double.Min(a, b), ToDouble(T.Min(x, y)), $"Min({a}, {b})");
                AssertSameDouble(double.MaxNumber(a, b), ToDouble(T.MaxNumber(x, y)), $"MaxNumber({a}, {b})");
                AssertSameDouble(double.MinNumber(a, b), ToDouble(T.MinNumber(x, y)), $"MinNumber({a}, {b})");
                AssertSameDouble(double.MaxMagnitude(a, b), ToDouble(T.MaxMagnitude(x, y)), $"MaxMagnitude({a}, {b})");
                AssertSameDouble(double.MinMagnitude(a, b), ToDouble(T.MinMagnitude(x, y)), $"MinMagnitude({a}, {b})");
                AssertSameDouble(double.MaxMagnitudeNumber(a, b), ToDouble(T.MaxMagnitudeNumber(x, y)), $"MaxMagnitudeNumber({a}, {b})");
                AssertSameDouble(double.MinMagnitudeNumber(a, b), ToDouble(T.MinMagnitudeNumber(x, y)), $"MinMagnitudeNumber({a}, {b})");
                AssertSameDouble(double.CopySign(a, b), ToDouble(T.CopySign(x, y)), $"CopySign({a}, {b})");
                Assert.Equal(a.CompareTo(b), x.CompareTo(y));
                Assert.Equal(a.Equals(b), x.Equals(y));
                Assert.Equal(a == b, x == y);
                Assert.Equal(a != b, x != y);
                Assert.Equal(a < b, x < y);
                Assert.Equal(a <= b, x <= y);
                Assert.Equal(a > b, x > y);
                Assert.Equal(a >= b, x >= y);
                if (x.Equals(y))
                {
                    Assert.Equal(x.GetHashCode(), y.GetHashCode());
                }
            }
        }
    }

    [Fact]
    public void Integer_conversions_saturate_or_throw_like_double()
    {
        var random = new Random(43);
        for (int i = 0; i < RandomCount; i++)
        {
            double a = random.Next(2) == 0
                ? BinaryFloatFormatTests.RandomDouble(random)
                : (random.NextDouble() - 0.5) * Math.Pow(2, random.Next(0, 70));
            T x = FromDouble(a);
            Assert.Equal(int.CreateSaturating(a), int.CreateSaturating(x));
            Assert.Equal(long.CreateSaturating(a), long.CreateSaturating(x));
            Assert.Equal(ulong.CreateSaturating(a), ulong.CreateSaturating(x));
            Assert.Equal(byte.CreateTruncating(a), byte.CreateTruncating(x));
            Assert.Equal(Int128.CreateSaturating(a), Int128.CreateSaturating(x));
            bool doubleThrows = Throws(() => int.CreateChecked(a));
            Assert.Equal(doubleThrows, Throws(() => int.CreateChecked(x)));
            if (!doubleThrows)
            {
                Assert.Equal(int.CreateChecked(a), int.CreateChecked(x));
            }
        }
    }

    private static bool Throws(Action action)
    {
        try
        {
            action();
            return false;
        }
        catch (OverflowException)
        {
            return true;
        }
    }

    [Fact]
    public void Integers_convert_exactly_when_they_fit_the_precision()
    {
        var random = new Random(44);
        for (int i = 0; i < RandomCount; i++)
        {
            long n = random.NextInt64(long.MinValue, long.MaxValue);
            T x = T.CreateChecked(n);
            Assert.Equal(n, long.CreateChecked(x));
            Assert.Equal((BigInteger)n, BigInteger.CreateChecked(x));
        }

        // 2^p + 1 is the least positive integer that does not fit: it is a tie and rounds to even, 2^p.
        BigInteger limit = BigInteger.One << Precision;
        Assert.Equal(limit, BigInteger.CreateChecked(T.CreateChecked(limit + 1)));
        Assert.Equal(limit + 2, BigInteger.CreateChecked(T.CreateChecked(limit + 3) - T.CreateChecked(2)));
        Assert.Equal(limit - 1, BigInteger.CreateChecked(T.CreateChecked(limit - 1)));
    }

    [Fact]
    public void Directed_rounding_operations_round_in_the_requested_direction()
    {
        T one = T.One;
        T tiny = T.ScaleB(T.One, -(Precision + 5));
        Assert.Equal(one, Add(one, tiny, MidpointRounding.ToEven));
        Assert.Equal(T.BitIncrement(one), Add(one, tiny, MidpointRounding.ToPositiveInfinity));
        Assert.Equal(one, Add(one, tiny, MidpointRounding.ToNegativeInfinity));
        Assert.Equal(T.BitDecrement(one), Add(one, -tiny, MidpointRounding.ToZero));
        Assert.Equal(-T.BitIncrement(one), Add(-one, -tiny, MidpointRounding.ToNegativeInfinity));

        T three = T.CreateChecked(3);
        T third = Divide(one, three, MidpointRounding.ToEven);
        Assert.Equal(T.BitIncrement(Divide(one, three, MidpointRounding.ToNegativeInfinity)), Divide(one, three, MidpointRounding.ToPositiveInfinity));
        Assert.True(third == Divide(one, three, MidpointRounding.ToNegativeInfinity) || third == Divide(one, three, MidpointRounding.ToPositiveInfinity));
        Assert.Equal(-Divide(one, three, MidpointRounding.ToPositiveInfinity), Divide(-one, three, MidpointRounding.ToNegativeInfinity));
        Assert.Throws<ArgumentOutOfRangeException>(() => Add(one, one, (MidpointRounding)7));
    }

    [Fact]
    public void Limits_have_the_IEEE_754_values()
    {
        Assert.Equal(T.ScaleB(T.One, MaxExponent) * (T.CreateChecked(2) - T.ScaleB(T.One, 1 - Precision)), T.MaxValue);
        Assert.Equal(-T.MaxValue, T.MinValue);
        Assert.Equal(T.ScaleB(T.One, 1 - MaxExponent - (Precision - 1)), T.Epsilon);
        Assert.Equal(T.ScaleB(T.One, 1 - Precision), T.BitIncrement(T.One) - T.One);
        Assert.True(T.IsSubnormal(T.Epsilon));
        Assert.True(T.IsNormal(T.ScaleB(T.One, 1 - MaxExponent)));
        Assert.False(T.IsNormal(T.BitDecrement(T.ScaleB(T.One, 1 - MaxExponent))));
        Assert.Equal(T.PositiveInfinity, T.MaxValue * T.CreateChecked(2));
        Assert.Equal(T.PositiveInfinity, T.BitIncrement(T.MaxValue));
        Assert.Equal(T.MinValue, T.BitIncrement(T.NegativeInfinity));
        Assert.Equal(T.Zero, T.Epsilon / T.CreateChecked(2));
        Assert.True(T.IsNegative(-T.Epsilon / T.CreateChecked(2)));
        Assert.True(T.IsNaN(T.Zero / T.Zero));
        Assert.True(T.IsNaN(T.AllBitsSet));
        Assert.Equal(-T.One, T.NegativeOne);
        Assert.True(T.IsNegative(T.NegativeZero) && T.IsZero(T.NegativeZero));
        Assert.Equal(2, T.Radix);
    }

    [Fact]
    public void Equality_treats_NaNs_as_equal_and_signed_zeros_as_equal_but_operators_are_IEEE()
    {
        T nan = T.NaN;
        T otherNaN = FromBits(ToBits(T.NaN) | BigInteger.One);
        Assert.True(nan.Equals(otherNaN));
        Assert.Equal(nan.GetHashCode(), otherNaN.GetHashCode());
        Assert.False(nan == otherNaN);
        T sameNaN = nan;
        Assert.True(nan != sameNaN);
        Assert.True(T.Zero.Equals(T.NegativeZero));
        Assert.True(T.Zero == T.NegativeZero);
        Assert.Equal(T.Zero.GetHashCode(), T.NegativeZero.GetHashCode());
        Assert.Equal(-1, nan.CompareTo(T.NegativeInfinity));
        Assert.Equal(0, nan.CompareTo(otherNaN));
        Assert.Equal(1, T.One.CompareTo((object?)null));
        Assert.Throws<ArgumentException>(() => T.One.CompareTo((object)1.0));
    }

    [Fact]
    public void Random_bit_patterns_round_trip_through_canonical_and_hexadecimal_text()
    {
        var random = new Random(45);
        for (int i = 0; i < TextSampleCount; i++)
        {
            T x = RandomBits(random);
            string text = x.ToString(null, CultureInfo.InvariantCulture);
            T back = T.Parse(text, CultureInfo.InvariantCulture);
            if (T.IsNaN(x))
            {
                Assert.Equal("NaN", text);
                Assert.Equal(ToBits(x), ToBits(T.Parse(ToHexString(x), CultureInfo.InvariantCulture)));
                continue;
            }

            Assert.Equal(ToBits(x), ToBits(back));
            Assert.Equal(ToBits(x), ToBits(T.Parse(ToHexString(x), CultureInfo.InvariantCulture)));
        }
    }

    /// <summary>The canonical digits are the shortest: no decimal with one digit fewer reads back to the same value.</summary>
    [Fact]
    public void Canonical_text_is_the_shortest_that_round_trips()
    {
        var random = new Random(46);
        for (int i = 0; i < 300; i++)
        {
            T x = T.Abs(RandomBits(random));
            if (!T.IsFinite(x) || T.IsZero(x))
            {
                continue;
            }

            (string digits, long exponent) = SplitCanonical(x.ToString(null, CultureInfo.InvariantCulture));
            if (digits.Length == 1)
            {
                continue;
            }

            BigInteger shorter = BigInteger.Parse(digits[..^1], CultureInfo.InvariantCulture);
            foreach (BigInteger candidate in new[] { shorter, shorter + 1 })
            {
                string text = candidate.ToString(CultureInfo.InvariantCulture) + "e" + (exponent - digits.Length + 2).ToString(CultureInfo.InvariantCulture);
                Assert.NotEqual(ToBits(x), ToBits(T.Parse(text, CultureInfo.InvariantCulture)));
            }
        }
    }

    private static (string Digits, long Exponent) SplitCanonical(string text)
    {
        int e = text.IndexOf('e', StringComparison.Ordinal);
        long exponent = 0;
        string mantissa = text;
        if (e >= 0)
        {
            exponent = long.Parse(text[(e + 1)..], CultureInfo.InvariantCulture);
            mantissa = text[..e];
        }

        int point = mantissa.IndexOf('.', StringComparison.Ordinal);
        string integerPart = point < 0 ? mantissa : mantissa[..point];
        string all = integerPart + (point < 0 ? string.Empty : mantissa[(point + 1)..]);
        int leading = all.Length - all.TrimStart('0').Length;
        return (all.Trim('0'), exponent + integerPart.Length - 1 - leading);
    }

    [Theory]
    [InlineData("0", "0")]
    [InlineData("-0", "-0")]
    [InlineData("0.1", "0.1")]
    [InlineData("1.50", "1.5")]
    [InlineData("1E5", "100000")]
    [InlineData("123456789012345678901", "123456789012345678901")]
    [InlineData("1234567890123456789012", "1.234567890123456789012e+21")]
    [InlineData("12345678901234567890", "12345678901234567890")]
    [InlineData("0.000001", "1e-6")]
    [InlineData("0.00001", "0.00001")]
    [InlineData("-1.5e-7", "-1.5e-7")]
    [InlineData("NaN", "NaN")]
    [InlineData("Infinity", "Infinity")]
    [InlineData("-Infinity", "-Infinity")]
    [InlineData("0x1.8p+1", "3")]
    [InlineData("+007.50E+1", "75")]
    [InlineData("1e999999", "Infinity")]
    [InlineData("-1e-999999", "-0")]
    public void Text_parses_and_formats_canonically(string text, string canonical)
    {
        Assert.Equal(canonical, T.Parse(text, CultureInfo.InvariantCulture).ToString(null, null));
        Assert.Equal(canonical, T.Parse(Encoding.UTF8.GetBytes(text), CultureInfo.InvariantCulture).ToString(null, null));
    }

    [Theory]
    [InlineData("")]
    [InlineData(" 1")]
    [InlineData("+-1")]
    [InlineData("1,5")]
    [InlineData("∞")]
    [InlineData("infinity")]
    public void Malformed_text_is_rejected(string text)
    {
        Assert.False(T.TryParse(text, CultureInfo.InvariantCulture, out _));
        Assert.Throws<FormatException>(() => T.Parse(text, CultureInfo.InvariantCulture));
        Assert.False(T.TryParse(Encoding.UTF8.GetBytes(text), CultureInfo.InvariantCulture, out _));
    }

    [Fact]
    public void Formatting_writes_UTF_16_and_UTF_8_and_rejects_format_strings_and_small_buffers()
    {
        T x = T.Parse("-12.375", CultureInfo.InvariantCulture);
        Span<char> chars = stackalloc char[16];
        Assert.True(x.TryFormat(chars, out int written, default, CultureInfo.GetCultureInfo("de-DE")));
        Assert.Equal("-12.375", chars[..written].ToString());
        Span<byte> bytes = stackalloc byte[16];
        Assert.True(((IUtf8SpanFormattable)x).TryFormat(bytes, out written, default, null));
        Assert.Equal("-12.375"u8.ToArray(), bytes[..written].ToArray());
        Assert.False(x.TryFormat(chars[..3], out written, default, null));
        Assert.Equal(0, written);
        Assert.False(((IUtf8SpanFormattable)x).TryFormat(bytes[..3], out written, default, null));
        Assert.Throws<FormatException>(() => x.ToString("F2", CultureInfo.InvariantCulture));
        Assert.Equal("-12.375", x.ToString(null, CultureInfo.GetCultureInfo("fr-FR")));
        Assert.Equal("-12.375", string.Create(CultureInfo.GetCultureInfo("de-DE"), $"{x}"));
    }

    [Fact]
    public void Decimals_convert_both_ways_exactly()
    {
        var random = new Random(47);
        for (int i = 0; i < 5000; i++)
        {
            decimal d = new(random.Next(), random.Next(), random.Next(), random.Next(2) == 0, (byte)random.Next(29));
            Assert.Equal(d, ToDecimal(FromDecimal(d)));
        }

        Assert.Equal(0.1m, ToDecimal(T.Parse("0.1", CultureInfo.InvariantCulture)));
        Assert.Equal(decimal.MaxValue, ToDecimal(FromDecimal(decimal.MaxValue)));
        Assert.Throws<OverflowException>(() => ToDecimal(T.NaN));
        Assert.Throws<OverflowException>(() => ToDecimal(FromDecimal(decimal.MaxValue) * T.CreateChecked(2)));
        Assert.Equal(decimal.MaxValue, decimal.CreateSaturating(T.PositiveInfinity));
        Assert.Equal(0m, decimal.CreateSaturating(T.NaN));
    }

    [Theory]
    [InlineData(0.25, 1)]
    [InlineData(-0.25, 1)]
    [InlineData(0.375, 2)]
    [InlineData(2.5, 0)]
    [InlineData(-2.5, 0)]
    [InlineData(1.125, 2)]
    [InlineData(0.0625, 3)]
    [InlineData(123.456, 2)]
    public void Rounding_to_decimal_digits_matches_decimal_Round(double value, int digits)
    {
        foreach (MidpointRounding mode in Enum.GetValues<MidpointRounding>())
        {
            decimal expected = decimal.Round((decimal)value, digits, mode);
            T actual = T.Round(FromDouble(value), digits, mode);
            Assert.Equal(expected, ToDecimal(actual));
        }

        Assert.Throws<ArgumentOutOfRangeException>(() => T.Round(T.One, -1, MidpointRounding.ToEven));
    }

    [Fact]
    public void Exponent_and_significand_are_written_as_double_writes_them()
    {
        T three = T.CreateChecked(3);
        Assert.Equal(ExponentByteCount, three.GetExponentByteCount());
        Assert.Equal(Precision, three.GetSignificandBitLength());
        Assert.Equal(TotalBits / 8, three.GetSignificandByteCount());
        Span<byte> buffer = stackalloc byte[TotalBits / 8];
        Assert.True(three.TryWriteExponentLittleEndian(buffer, out int written));
        Assert.Equal(ExponentByteCount, written);
        Assert.Equal(1, buffer[0]);
        Assert.True(three.TryWriteSignificandBigEndian(buffer, out written));
        Assert.Equal(new BigInteger(3) << (Precision - 2), new BigInteger(buffer[..written], isUnsigned: true, isBigEndian: true));
        Assert.True(three.TryWriteSignificandLittleEndian(buffer, out written));
        Assert.Equal(new BigInteger(3) << (Precision - 2), new BigInteger(buffer[..written], isUnsigned: true));
        Assert.False(three.TryWriteSignificandLittleEndian(buffer[..1], out _));

        // Matches double's shortest exponent length for the same unbiased exponent.
        Assert.Equal(((IFloatingPoint<double>)3.0).GetExponentShortestBitLength(), three.GetExponentShortestBitLength());
        Assert.Equal(((IFloatingPoint<double>)0.25).GetExponentShortestBitLength(), FromDouble(0.25).GetExponentShortestBitLength());
    }

    [Fact]
    public void Elementary_functions_reach_the_soft_float_kernels_and_agree_with_Math_within_one_ulp()
    {
        var random = new Random(50);
        for (int i = 0; i < 200; i++)
        {
            double a = (random.NextDouble() * 20) - 10;
            T x = FromDouble(a);
            AssertWithinOneUlp(Math.Exp(a), ToDouble(T.Exp(x)), $"exp {a:R}");
            AssertWithinOneUlp(Math.Sin(a), ToDouble(T.Sin(x)), $"sin {a:R}");
            AssertWithinOneUlp(Math.Atan(a), ToDouble(T.Atan(x)), $"atan {a:R}");
            AssertWithinOneUlp(Math.Log(Math.Abs(a)), ToDouble(T.Log(T.Abs(x))), $"log {a:R}");
            AssertWithinOneUlp(Math.Pow(Math.Abs(a), 1.25), ToDouble(T.Pow(T.Abs(x), FromDouble(1.25))), $"pow {a:R}");
        }

        Assert.StartsWith("3.14159265358979323846264338327950", T.Pi.ToString(null, null), StringComparison.Ordinal);
        Assert.StartsWith("2.71828182845904523536028747135266", T.E.ToString(null, null), StringComparison.Ordinal);
        Assert.Equal(T.Pi + T.Pi, T.Tau);
        Assert.Equal(T.One, T.Exp(T.Zero));
        Assert.Equal(T.CreateChecked(3), T.Cbrt(T.CreateChecked(27)));
        Assert.Equal(T.CreateChecked(10), T.Log10(T.CreateChecked(1e10)));
    }

    private static void AssertWithinOneUlp(double expected, double actual, string what)
    {
        Assert.True(
            actual == expected || actual == Math.BitIncrement(expected) || actual == Math.BitDecrement(expected),
            $"{what}: expected {expected:R}, got {actual:R}");
    }

    [Fact]
    public void Generic_math_code_runs_on_the_type()
    {
        T sum = Sum(Enumerable.Range(1, 100).Select(T.CreateChecked));
        Assert.Equal(T.CreateChecked(5050), sum);
        T third = T.One / T.CreateChecked(3);
        Assert.Equal(T.One, T.Round(third * T.CreateChecked(3)));
        Assert.Equal(T.CreateChecked(0.5), Midpoint(T.Zero, T.One));
        Assert.Equal(T.CreateChecked(4), T.Clamp(T.CreateChecked(9), T.One, T.CreateChecked(4)));
        Assert.Equal(T.CreateChecked(7), T.FusedMultiplyAdd(T.CreateChecked(2), T.CreateChecked(3), T.One));
        Assert.Equal(T.CreateChecked(12), T.ScaleB(T.CreateChecked(3), 2));
        T value = T.CreateChecked(1.5);
        value++;
        Assert.Equal(T.CreateChecked(2.5), value);
    }

    private static TNumber Sum<TNumber>(IEnumerable<TNumber> values)
        where TNumber : INumber<TNumber>
    {
        TNumber total = TNumber.AdditiveIdentity;
        foreach (TNumber v in values)
        {
            total += v;
        }

        return total;
    }

    private static TFloat Midpoint<TFloat>(TFloat a, TFloat b)
        where TFloat : IFloatingPointIeee754<TFloat> => TFloat.Lerp(a, b, TFloat.CreateChecked(0.5));
}

public class Float128Tests : FloatTypeTests<Float128>
{
    protected override int Precision => 113;

    protected override int MaxExponent => 16383;

    protected override int ExponentByteCount => 2;

    protected override Float128 FromDouble(double value) => value;

    protected override double ToDouble(Float128 value) => (double)value;

    protected override BigInteger ToBits(Float128 value) => value.ToBits();

    protected override Float128 FromBits(BigInteger bits) => Float128.FromBits((UInt128)bits);

    protected override Float128 Add(Float128 left, Float128 right, MidpointRounding mode) => Float128.Add(left, right, mode);

    protected override Float128 Divide(Float128 left, Float128 right, MidpointRounding mode) => Float128.Divide(left, right, mode);

    protected override string ToHexString(Float128 value) => value.ToHexString();

    protected override decimal ToDecimal(Float128 value) => (decimal)value;

    protected override Float128 FromDecimal(decimal value) => (Float128)value;

    [Fact]
    public void Known_binary128_encodings()
    {
        Assert.Equal(UInt128.Parse("3FFF0000000000000000000000000000", NumberStyles.HexNumber, CultureInfo.InvariantCulture), Float128.One.ToBits());
        Assert.Equal(UInt128.Parse("7FFEFFFFFFFFFFFFFFFFFFFFFFFFFFFF", NumberStyles.HexNumber, CultureInfo.InvariantCulture), Float128.MaxValue.ToBits());
        Assert.Equal(UInt128.Parse("7FFF8000000000000000000000000000", NumberStyles.HexNumber, CultureInfo.InvariantCulture), Float128.NaN.ToBits());
        Assert.Equal(UInt128.Parse("C0000000000000000000000000000000", NumberStyles.HexNumber, CultureInfo.InvariantCulture), ((Float128)(-2.0)).ToBits());
        Assert.Equal("0x1.ffffffffffffffffffffffffffffp+16383", Float128.MaxValue.ToHexString());
        Assert.Equal("0x1p-16494", Float128.Epsilon.ToHexString());
    }

    [Fact]
    public void Binary128_one_third_has_the_expected_encoding()
    {
        // 1/3 = 0x1.5555…p−2: the 112-bit trailing significand is 0x5555…5 rounded to nearest (the next bit is 0).
        Float128 third = Float128.One / 3;
        Assert.Equal("0x1.5555555555555555555555555555p-2", third.ToHexString());
        Assert.Equal("0.3333333333333333333333333333333333", third.ToString());
    }
}

public class Float256Tests : FloatTypeTests<Float256>
{
    protected override int Precision => 237;

    protected override int TextSampleCount => 600;

    protected override int MaxExponent => 262143;

    protected override int ExponentByteCount => 4;

    protected override Float256 FromDouble(double value) => value;

    protected override double ToDouble(Float256 value) => (double)value;

    protected override BigInteger ToBits(Float256 value) => ((BigInteger)value.UpperBits << 128) | value.LowerBits;

    protected override Float256 FromBits(BigInteger bits) => Float256.FromBits((UInt128)(bits >> 128), (UInt128)(bits & UInt128.MaxValue));

    protected override Float256 Add(Float256 left, Float256 right, MidpointRounding mode) => Float256.Add(left, right, mode);

    protected override Float256 Divide(Float256 left, Float256 right, MidpointRounding mode) => Float256.Divide(left, right, mode);

    protected override string ToHexString(Float256 value) => value.ToHexString();

    protected override decimal ToDecimal(Float256 value) => (decimal)value;

    protected override Float256 FromDecimal(decimal value) => (Float256)value;

    [Fact]
    public void Known_binary256_encodings()
    {
        Assert.Equal(UInt128.Parse("3FFFF000000000000000000000000000", NumberStyles.HexNumber, CultureInfo.InvariantCulture), Float256.One.UpperBits);
        Assert.Equal(UInt128.Zero, Float256.One.LowerBits);
        Assert.Equal(UInt128.Parse("7FFFF800000000000000000000000000", NumberStyles.HexNumber, CultureInfo.InvariantCulture), Float256.NaN.UpperBits);
        Assert.Equal("0x1p-262378", Float256.Epsilon.ToHexString());
    }

    [Fact]
    public void Binary128_values_widen_exactly_and_narrow_correctly_rounded()
    {
        var random = new Random(48);
        for (int i = 0; i < 5000; i++)
        {
            var bytes = new byte[16];
            random.NextBytes(bytes);
            Float128 narrow = Float128.FromBits(new UInt128(BitConverter.ToUInt64(bytes, 8), BitConverter.ToUInt64(bytes, 0)));
            Float256 wide = narrow;
            Assert.Equal(narrow.ToBits(), ((Float128)wide).ToBits());
            if (Float128.IsFinite(narrow))
            {
                Assert.Equal(narrow.ToString(), ((Float128)Float256.Parse(narrow.ToString(), CultureInfo.InvariantCulture)).ToString());
            }
        }

        // 1 + 2^-113 is a tie between binary128 neighbours 1 and 1 + 2^-112: it rounds to even, 1.
        Float256 tie = Float256.One + Float256.ScaleB(Float256.One, -113);
        Assert.Equal(Float128.One, (Float128)tie);
        Assert.Equal(Float128.BitIncrement(Float128.One), (Float128)Float256.BitIncrement(tie));
        Assert.Equal(Float256.One, Float256.CreateChecked(Float128.One));
        Assert.Equal(Float128.One, Float128.CreateChecked(Float256.One));
    }

    [Fact]
    public void Int128_values_convert_exactly()
    {
        var random = new Random(49);
        for (int i = 0; i < 5000; i++)
        {
            Int128 n = new((ulong)random.NextInt64(), (ulong)random.NextInt64());
            Float256 x = n;
            Assert.Equal(n, (Int128)x);
            Assert.Equal(n, Int128.CreateChecked(x));
        }

        Assert.Equal(Int128.MaxValue, (Int128)(Float256)Int128.MaxValue);
        Assert.Throws<OverflowException>(() => checked((Int128)((Float256)Int128.MaxValue + Float256.One)));
    }
}
