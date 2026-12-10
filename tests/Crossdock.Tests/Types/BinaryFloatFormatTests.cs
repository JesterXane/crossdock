using System.Globalization;
using System.Numerics;
using Crossdock.Infrastructure.Types;

namespace Crossdock.Tests.Types;

/// <summary>
/// The generic soft-float core, instantiated at binary16, binary32 and binary64 and checked bit for bit against .NET's
/// hardware <see cref="float"/> and <see cref="double"/> and its <see cref="Half"/>. The same code runs at binary128
/// and binary256, so this is the main evidence that those formats are right.
/// </summary>
public class BinaryFloatFormatTests
{
    private static readonly BinaryFloatFormat F64 = BinaryFloatFormat.Binary64;
    private static readonly BinaryFloatFormat F32 = BinaryFloatFormat.Binary32;
    private static readonly BinaryFloatFormat F16 = BinaryFloatFormat.Binary16;

    private const int RandomCount = 40_000;

    internal static BigInteger Bits(double value) => new(BitConverter.DoubleToUInt64Bits(value));

    internal static BigInteger Bits(float value) => new(BitConverter.SingleToUInt32Bits(value));

    internal static double ToDouble(BigInteger bits) => BitConverter.UInt64BitsToDouble((ulong)bits);

    internal static float ToSingle(BigInteger bits) => BitConverter.UInt32BitsToSingle((uint)bits);

    internal static readonly double[] SpecialDoubles =
    [
        0.0, -0.0, double.Epsilon, -double.Epsilon, 2 * double.Epsilon, BitConverter.UInt64BitsToDouble(0x000F_FFFF_FFFF_FFFF),
        BitConverter.UInt64BitsToDouble(0x0010_0000_0000_0000), -BitConverter.UInt64BitsToDouble(0x0010_0000_0000_0000),
        BitConverter.UInt64BitsToDouble(0x0010_0000_0000_0001), 1.0, -1.0, 0.5, 1.5, 2.0, 3.0, 0.1, -0.1, 1.0 / 3.0,
        1.0 + double.Epsilon * 0, Math.BitIncrement(1.0), Math.BitDecrement(1.0), 2.5, -2.5, 0.75, 1e308, -1e308,
        double.MaxValue, double.MinValue, Math.BitDecrement(double.MaxValue), double.PositiveInfinity, double.NegativeInfinity,
        double.NaN, 4503599627370496.0, 4503599627370497.0, 9007199254740993.0, 1e-310, 123456.789, Math.PI, Math.E,
        1e22, 1e23, 5e-324, 2.2250738585072009e-308, 1.7976931348623157e308,
    ];

    /// <summary>Doubles of several shapes: raw bit patterns (all exponents), values near 1, near each other and special values.</summary>
    internal static double RandomDouble(Random random)
    {
        switch (random.Next(6))
        {
            case 0:
                return BitConverter.UInt64BitsToDouble((ulong)random.NextInt64() ^ ((ulong)random.Next(2) << 63));
            case 1:
                return SpecialDoubles[random.Next(SpecialDoubles.Length)];
            case 2:
                return (random.NextDouble() - 0.5) * Math.Pow(2, random.Next(-60, 60));
            case 3:
                // Few significant bits, so sums and products are often exact or ties.
                return random.Next(-64, 64) * Math.Pow(2, random.Next(-8, 8));
            case 4:
                // Subnormals and values near the bottom of the normal range.
                return BitConverter.UInt64BitsToDouble((ulong)random.NextInt64(0, 0x0030_0000_0000_0000) | ((ulong)random.Next(2) << 63));
            default:
                // Near the top of the range, to overflow.
                return BitConverter.UInt64BitsToDouble((ulong)random.NextInt64(0x7FD0_0000_0000_0000, 0x7FF0_0000_0000_0000) | ((ulong)random.Next(2) << 63));
        }
    }

    private static void AssertSame(double expected, BigInteger actual, string what)
    {
        double got = ToDouble(actual);
        if (double.IsNaN(expected))
        {
            Assert.True(double.IsNaN(got), $"{what}: expected NaN, got {got:R}");
            return;
        }

        Assert.True(
            BitConverter.DoubleToUInt64Bits(expected) == BitConverter.DoubleToUInt64Bits(got),
            $"{what}: expected {expected:R} (0x{BitConverter.DoubleToUInt64Bits(expected):X16}), got {got:R} (0x{(ulong)actual:X16})");
    }

    private static void AssertSame(float expected, BigInteger actual, string what)
    {
        float got = ToSingle(actual);
        if (float.IsNaN(expected))
        {
            Assert.True(float.IsNaN(got), $"{what}: expected NaN, got {got:R}");
            return;
        }

        Assert.True(
            BitConverter.SingleToUInt32Bits(expected) == BitConverter.SingleToUInt32Bits(got),
            $"{what}: expected {expected:R}, got {got:R}");
    }

    [Fact]
    public void The_formats_have_the_parameters_of_IEEE_754_2019_table_3_5()
    {
        Assert.Equal((113, 16383, 128), (BinaryFloatFormat.Binary128.Precision, BinaryFloatFormat.Binary128.MaxExponent, BinaryFloatFormat.Binary128.TotalBits));
        Assert.Equal((237, 262143, 256), (BinaryFloatFormat.Binary256.Precision, BinaryFloatFormat.Binary256.MaxExponent, BinaryFloatFormat.Binary256.TotalBits));
        Assert.Equal((53, 1023, 64), (F64.Precision, F64.MaxExponent, F64.TotalBits));
        Assert.Equal((24, 127, 32), (F32.Precision, F32.MaxExponent, F32.TotalBits));
        Assert.Equal((11, 15, 16), (F16.Precision, F16.MaxExponent, F16.TotalBits));
        Assert.Equal(-16382, BinaryFloatFormat.Binary128.MinExponent);
        Assert.Equal(-262142, BinaryFloatFormat.Binary256.MinExponent);
    }

    [Fact]
    public void Binary64_arithmetic_matches_hardware_double_bit_for_bit()
    {
        var random = new Random(23);
        for (int i = 0; i < RandomCount; i++)
        {
            double a = RandomDouble(random);
            double b = RandomDouble(random);
            BigInteger x = Bits(a);
            BigInteger y = Bits(b);
            AssertSame(a + b, F64.Add(x, y, MidpointRounding.ToEven), $"{a:R} + {b:R}");
            AssertSame(a - b, F64.Subtract(x, y, MidpointRounding.ToEven), $"{a:R} - {b:R}");
            AssertSame(a * b, F64.Multiply(x, y, MidpointRounding.ToEven), $"{a:R} * {b:R}");
            AssertSame(a / b, F64.Divide(x, y, MidpointRounding.ToEven), $"{a:R} / {b:R}");
            AssertSame(Math.Sqrt(a), F64.SquareRoot(x, MidpointRounding.ToEven), $"sqrt {a:R}");
            AssertSame(a % b, F64.TruncatedRemainder(x, y), $"{a:R} % {b:R}");
            AssertSame(Math.IEEERemainder(a, b), F64.Remainder(x, y), $"IEEERemainder({a:R}, {b:R})");
        }
    }

    [Fact]
    public void Binary64_fused_multiply_add_matches_hardware()
    {
        var random = new Random(24);
        for (int i = 0; i < RandomCount; i++)
        {
            double a = RandomDouble(random);
            double b = RandomDouble(random);
            double c = random.Next(3) == 0 ? -(a * b) : RandomDouble(random);
            AssertSame(Math.FusedMultiplyAdd(a, b, c), F64.FusedMultiplyAdd(Bits(a), Bits(b), Bits(c), MidpointRounding.ToEven), $"fma({a:R}, {b:R}, {c:R})");
        }
    }

    [Fact]
    public void Binary64_special_operands_match_hardware_in_every_combination()
    {
        foreach (double a in SpecialDoubles)
        {
            foreach (double b in SpecialDoubles)
            {
                BigInteger x = Bits(a);
                BigInteger y = Bits(b);
                AssertSame(a + b, F64.Add(x, y, MidpointRounding.ToEven), $"{a:R} + {b:R}");
                AssertSame(a - b, F64.Subtract(x, y, MidpointRounding.ToEven), $"{a:R} - {b:R}");
                AssertSame(a * b, F64.Multiply(x, y, MidpointRounding.ToEven), $"{a:R} * {b:R}");
                AssertSame(a / b, F64.Divide(x, y, MidpointRounding.ToEven), $"{a:R} / {b:R}");
                AssertSame(a % b, F64.TruncatedRemainder(x, y), $"{a:R} % {b:R}");
                AssertSame(Math.IEEERemainder(a, b), F64.Remainder(x, y), $"IEEERemainder({a:R}, {b:R})");
                foreach (double c in SpecialDoubles)
                {
                    AssertSame(Math.FusedMultiplyAdd(a, b, c), F64.FusedMultiplyAdd(x, y, Bits(c), MidpointRounding.ToEven), $"fma({a:R}, {b:R}, {c:R})");
                }
            }
        }
    }

    [Fact]
    public void Binary32_arithmetic_matches_hardware_float_bit_for_bit()
    {
        var random = new Random(25);
        for (int i = 0; i < RandomCount; i++)
        {
            float a = (float)RandomDouble(random);
            float b = random.Next(4) == 0 ? BitConverter.UInt32BitsToSingle((uint)random.Next() ^ ((uint)random.Next(2) << 31)) : (float)RandomDouble(random);
            float c = (float)RandomDouble(random);
            BigInteger x = Bits(a);
            BigInteger y = Bits(b);
            AssertSame(a + b, F32.Add(x, y, MidpointRounding.ToEven), $"{a:R} + {b:R}");
            AssertSame(a - b, F32.Subtract(x, y, MidpointRounding.ToEven), $"{a:R} - {b:R}");
            AssertSame(a * b, F32.Multiply(x, y, MidpointRounding.ToEven), $"{a:R} * {b:R}");
            AssertSame(a / b, F32.Divide(x, y, MidpointRounding.ToEven), $"{a:R} / {b:R}");
            AssertSame(MathF.Sqrt(a), F32.SquareRoot(x, MidpointRounding.ToEven), $"sqrt {a:R}");
            AssertSame(MathF.FusedMultiplyAdd(a, b, c), F32.FusedMultiplyAdd(x, y, Bits(c), MidpointRounding.ToEven), $"fma({a:R}, {b:R}, {c:R})");
        }
    }

    [Theory]
    [InlineData(MidpointRounding.ToEven)]
    [InlineData(MidpointRounding.AwayFromZero)]
    [InlineData(MidpointRounding.ToZero)]
    [InlineData(MidpointRounding.ToNegativeInfinity)]
    [InlineData(MidpointRounding.ToPositiveInfinity)]
    public void Round_to_integral_matches_Math_Round_in_each_mode(MidpointRounding mode)
    {
        var random = new Random(26);
        foreach (double a in SpecialDoubles)
        {
            AssertSame(Math.Round(a, mode), F64.RoundToIntegral(Bits(a), mode), $"round({a:R}, {mode})");
        }

        for (int i = 0; i < RandomCount; i++)
        {
            double a = random.Next(2) == 0 ? RandomDouble(random) : random.Next(-40, 40) * 0.25;
            AssertSame(Math.Round(a, mode), F64.RoundToIntegral(Bits(a), mode), $"round({a:R}, {mode})");
        }
    }

    /// <summary>
    /// Directed rounding checked through error-free transformations: TwoSum gives the exact error of a sum, and a fused
    /// multiply-add the exact error of a product, quotient and square root. From the sign of the error, roundTowardNegative
    /// and roundTowardPositive are the round-to-nearest result or its neighbour.
    /// </summary>
    [Fact]
    public void Directed_rounding_brackets_the_exact_result()
    {
        var random = new Random(27);
        for (int i = 0; i < RandomCount; i++)
        {
            double a = (random.NextDouble() - 0.5) * Math.Pow(2, random.Next(-200, 200));
            double b = (random.NextDouble() - 0.5) * Math.Pow(2, random.Next(-200, 200));
            if (random.Next(3) == 0)
            {
                b = random.Next(-16, 16) * Math.Pow(2, random.Next(-60, 60));
            }

            double sum = a + b;
            double bb = sum - a;
            double sumError = (a - (sum - bb)) + (b - bb);
            CheckDirected(F64.Add, Bits(a), Bits(b), sum, sumError, "+");

            double product = a * b;
            CheckDirected(F64.Multiply, Bits(a), Bits(b), product, Math.FusedMultiplyAdd(a, b, -product), "*");

            if (b != 0)
            {
                double quotient = a / b;
                // a − q·b is exact; the exact quotient exceeds q when that remainder has b's sign.
                double remainder = Math.FusedMultiplyAdd(-quotient, b, a);
                CheckDirected(F64.Divide, Bits(a), Bits(b), quotient, remainder * Math.Sign(b), "/");
            }

            double positive = Math.Abs(a);
            double root = Math.Sqrt(positive);
            CheckDirected((x, _, m) => F64.SquareRoot(x, m), Bits(positive), Bits(0.0), root, Math.FusedMultiplyAdd(-root, root, positive), "sqrt");
        }
    }

    private static void CheckDirected(Func<BigInteger, BigInteger, MidpointRounding, BigInteger> op, BigInteger x, BigInteger y, double nearest, double error, string what)
    {
        if (!double.IsFinite(nearest) || Math.Abs(nearest) < 1e-290 || double.IsNaN(error))
        {
            return;
        }

        double down = error < 0 ? Math.BitDecrement(nearest) : nearest;
        double up = error > 0 ? Math.BitIncrement(nearest) : nearest;
        AssertSame(nearest, op(x, y, MidpointRounding.ToEven), what + " nearest");
        AssertSame(down, op(x, y, MidpointRounding.ToNegativeInfinity), what + " down");
        AssertSame(up, op(x, y, MidpointRounding.ToPositiveInfinity), what + " up");
        AssertSame(nearest > 0 || (nearest == 0 && error > 0) ? down : up, op(x, y, MidpointRounding.ToZero), what + " toward zero");
    }

    [Fact]
    public void Ties_round_away_from_zero_only_in_AwayFromZero()
    {
        // binary16: 2049 is halfway between 2048 and 2050; 2051 between 2050 and 2052.
        BigInteger h2048 = F16.FromInteger(2048, MidpointRounding.ToEven);
        Assert.Equal(h2048, F16.FromInteger(2049, MidpointRounding.ToEven));
        Assert.Equal(F16.FromInteger(2050, MidpointRounding.ToEven), F16.FromInteger(2049, MidpointRounding.AwayFromZero));
        Assert.Equal(F16.FromInteger(2052, MidpointRounding.ToEven), F16.FromInteger(2051, MidpointRounding.ToEven));
        Assert.Equal(F16.FromInteger(2052, MidpointRounding.ToEven), F16.FromInteger(2051, MidpointRounding.AwayFromZero));
        Assert.Equal(F16.FromInteger(-2050, MidpointRounding.ToEven), F16.FromInteger(-2049, MidpointRounding.AwayFromZero));
        Assert.Equal(F16.FromInteger(-2048, MidpointRounding.ToEven), F16.FromInteger(-2049, MidpointRounding.ToPositiveInfinity));
        Assert.Equal(F16.FromInteger(-2050, MidpointRounding.ToEven), F16.FromInteger(-2049, MidpointRounding.ToNegativeInfinity));
        Assert.Equal(F16.FromInteger(-2048, MidpointRounding.ToEven), F16.FromInteger(-2049, MidpointRounding.ToZero));

        // binary64 sum with an exact tie: 2^53 + 1.
        BigInteger big = Bits(9007199254740992.0);
        Assert.Equal(Bits(9007199254740994.0), F64.Add(big, Bits(1.0), MidpointRounding.AwayFromZero));
        Assert.Equal(big, F64.Add(big, Bits(1.0), MidpointRounding.ToEven));
    }

    [Fact]
    public void Overflow_gives_infinity_or_the_largest_finite_value_by_mode()
    {
        BigInteger max = Bits(double.MaxValue);
        Assert.Equal(Bits(double.PositiveInfinity), F64.Add(max, max, MidpointRounding.ToEven));
        Assert.Equal(Bits(double.PositiveInfinity), F64.Add(max, max, MidpointRounding.AwayFromZero));
        Assert.Equal(max, F64.Add(max, max, MidpointRounding.ToZero));
        Assert.Equal(max, F64.Add(max, max, MidpointRounding.ToNegativeInfinity));
        Assert.Equal(Bits(double.PositiveInfinity), F64.Add(max, max, MidpointRounding.ToPositiveInfinity));
        BigInteger min = Bits(double.MinValue);
        Assert.Equal(Bits(double.NegativeInfinity), F64.Add(min, min, MidpointRounding.ToNegativeInfinity));
        Assert.Equal(min, F64.Add(min, min, MidpointRounding.ToPositiveInfinity));
    }

    [Fact]
    public void Exact_zero_sums_are_positive_except_when_rounding_toward_negative()
    {
        BigInteger one = Bits(1.0);
        BigInteger minusOne = Bits(-1.0);
        foreach (MidpointRounding mode in Enum.GetValues<MidpointRounding>())
        {
            BigInteger expected = mode == MidpointRounding.ToNegativeInfinity ? Bits(-0.0) : Bits(0.0);
            Assert.Equal(expected, F64.Add(one, minusOne, mode));
            Assert.Equal(expected, F64.Add(Bits(0.0), Bits(-0.0), mode));
            Assert.Equal(expected, F64.FusedMultiplyAdd(one, one, minusOne, mode));
            Assert.Equal(Bits(-0.0), F64.Add(Bits(-0.0), Bits(-0.0), mode));
        }
    }

    [Fact]
    public void NaN_results_are_quiet_keep_the_first_NaN_payload_or_are_the_default_NaN()
    {
        BigInteger defaultNaN = F64.DefaultNaN;
        Assert.Equal(new BigInteger(0x7FF8_0000_0000_0000UL), defaultNaN);
        BigInteger signaling = new(0x7FF0_0000_0000_0123UL);
        BigInteger quietWithPayload = new(0xFFF8_0000_0000_0456UL);
        BigInteger one = Bits(1.0);

        Assert.Equal(new BigInteger(0x7FF8_0000_0000_0123UL), F64.Add(signaling, one, MidpointRounding.ToEven));
        Assert.Equal(new BigInteger(0x7FF8_0000_0000_0123UL), F64.Add(one, signaling, MidpointRounding.ToEven));
        Assert.Equal(new BigInteger(0x7FF8_0000_0000_0123UL), F64.Multiply(signaling, quietWithPayload, MidpointRounding.ToEven));
        Assert.Equal(quietWithPayload, F64.Divide(quietWithPayload, signaling, MidpointRounding.ToEven));
        Assert.Equal(quietWithPayload, F64.Subtract(one, quietWithPayload, MidpointRounding.ToEven));
        Assert.Equal(quietWithPayload, F64.FusedMultiplyAdd(one, one, quietWithPayload, MidpointRounding.ToEven));
        Assert.Equal(new BigInteger(0x7FF8_0000_0000_0123UL), F64.SquareRoot(signaling, MidpointRounding.ToEven));

        Assert.Equal(defaultNaN, F64.Add(Bits(double.PositiveInfinity), Bits(double.NegativeInfinity), MidpointRounding.ToEven));
        Assert.Equal(defaultNaN, F64.Multiply(Bits(0.0), Bits(double.NegativeInfinity), MidpointRounding.ToEven));
        Assert.Equal(defaultNaN, F64.Divide(Bits(-0.0), Bits(0.0), MidpointRounding.ToEven));
        Assert.Equal(defaultNaN, F64.SquareRoot(Bits(-1.0), MidpointRounding.ToEven));
        Assert.Equal(defaultNaN, F64.FusedMultiplyAdd(Bits(double.PositiveInfinity), Bits(0.0), one, MidpointRounding.ToEven));
        Assert.Equal(defaultNaN, F64.Remainder(one, Bits(0.0)));
    }

    [Fact]
    public void Conversions_between_double_and_float_match_the_hardware()
    {
        var random = new Random(28);
        for (int i = 0; i < RandomCount; i++)
        {
            double d = RandomDouble(random);
            if (random.Next(3) == 0)
            {
                // Halfway between two floats.
                float f0 = (float)RandomDouble(random);
                d = ((double)f0 + Math.BitIncrement(f0)) / 2;
            }

            AssertSame((float)d, F32.ConvertFrom(F64, Bits(d), MidpointRounding.ToEven), $"(float){d:R}");
            float f = BitConverter.UInt32BitsToSingle((uint)random.Next() ^ ((uint)random.Next(2) << 31));
            AssertSame((double)f, F64.ConvertFrom(F32, Bits(f), MidpointRounding.ToEven), $"(double){f:R}");
            if (float.IsNaN(f))
            {
                Assert.Equal(BitConverter.DoubleToUInt64Bits(f), (ulong)F64.ConvertFrom(F32, Bits(f), MidpointRounding.ToEven));
            }
        }
    }

    [Fact]
    public void Every_Half_converts_to_double_exactly_and_back()
    {
        for (int pattern = 0; pattern <= ushort.MaxValue; pattern++)
        {
            Half h = BitConverter.UInt16BitsToHalf((ushort)pattern);
            BigInteger wide = F64.ConvertFrom(F16, new BigInteger(pattern), MidpointRounding.ToEven);
            AssertSame((double)h, wide, $"(double)Half 0x{pattern:X4}");
            if (!Half.IsNaN(h))
            {
                Assert.Equal(new BigInteger(pattern), F16.ConvertFrom(F64, wide, MidpointRounding.ToEven));
            }
        }
    }

    [Fact]
    public void Every_midpoint_between_adjacent_Halves_rounds_as_the_runtime_rounds_it()
    {
        for (int pattern = 0; pattern < 0x7C00; pattern++)
        {
            double low = (double)BitConverter.UInt16BitsToHalf((ushort)pattern);
            double high = (double)BitConverter.UInt16BitsToHalf((ushort)(pattern + 1));
            foreach (double d in new[] { (low + high) / 2, -(low + high) / 2, Math.BitIncrement((low + high) / 2), Math.BitDecrement((low + high) / 2) })
            {
                Half expected = (Half)d;
                Assert.Equal(
                    new BigInteger(BitConverter.HalfToUInt16Bits(expected)),
                    F16.ConvertFrom(F64, Bits(d), MidpointRounding.ToEven));
            }
        }
    }

    [Fact]
    public void Scale_b_next_up_next_down_and_log_b_match_Math()
    {
        var random = new Random(29);
        for (int i = 0; i < RandomCount; i++)
        {
            double a = RandomDouble(random);
            int n = random.Next(-2200, 2200);
            AssertSame(Math.ScaleB(a, n), F64.ScaleB(Bits(a), n, MidpointRounding.ToEven), $"ScaleB({a:R}, {n})");
            AssertSame(Math.BitIncrement(a), F64.NextUp(Bits(a)), $"BitIncrement({a:R})");
            AssertSame(Math.BitDecrement(a), F64.NextDown(Bits(a)), $"BitDecrement({a:R})");
            if (double.IsFinite(a) && a != 0)
            {
                Assert.Equal(Math.ILogB(a), (int)F64.LogB(Bits(a)));
            }
        }
    }

    [Fact]
    public void Comparison_orders_numerically_and_reports_unordered_NaN()
    {
        var random = new Random(30);
        for (int i = 0; i < RandomCount; i++)
        {
            double a = RandomDouble(random);
            double b = RandomDouble(random);
            int? c = F64.Compare(Bits(a), Bits(b));
            if (double.IsNaN(a) || double.IsNaN(b))
            {
                Assert.Null(c);
            }
            else
            {
                Assert.Equal(a < b ? -1 : a > b ? 1 : 0, c);
            }
        }
    }

    // ---- Text -------------------------------------------------------------------------------------------------------

    /// <summary>Splits .NET's shortest round-trip text ("R") into significant digits and the scientific exponent.</summary>
    internal static (string Digits, long Exponent) RuntimeDigits(string text)
    {
        text = text.TrimStart('-');
        long exponent = 0;
        int e = text.IndexOf('E', StringComparison.Ordinal);
        if (e >= 0)
        {
            exponent = long.Parse(text[(e + 1)..], CultureInfo.InvariantCulture);
            text = text[..e];
        }

        int point = text.IndexOf('.', StringComparison.Ordinal);
        string integerPart = point < 0 ? text : text[..point];
        string fraction = point < 0 ? string.Empty : text[(point + 1)..];
        string all = integerPart + fraction;
        int leading = all.Length - all.TrimStart('0').Length;
        string digits = all.Trim('0');
        return (digits, exponent + integerPart.Length - 1 - leading);
    }

    [Fact]
    public void Shortest_digits_match_the_runtime_shortest_round_trip_text_for_double_and_float()
    {
        var random = new Random(31);
        for (int i = 0; i < RandomCount; i++)
        {
            double d = RandomDouble(random);
            if (!double.IsFinite(d) || d == 0)
            {
                continue;
            }

            Assert.Equal(RuntimeDigits(d.ToString("R", CultureInfo.InvariantCulture)), BinaryFloatText.ShortestDigits(F64, F64.Unpack(Bits(d))));
            float f = (float)d;
            if (float.IsFinite(f) && f != 0)
            {
                Assert.Equal(RuntimeDigits(f.ToString("R", CultureInfo.InvariantCulture)), BinaryFloatText.ShortestDigits(F32, F32.Unpack(Bits(f))));
            }
        }
    }

    [Fact]
    public void Every_Half_formats_to_the_runtime_shortest_digits()
    {
        for (int pattern = 0; pattern < 0x7C00; pattern++)
        {
            foreach (int sign in new[] { 0, 0x8000 })
            {
                Half h = BitConverter.UInt16BitsToHalf((ushort)(pattern | sign));
                string text = BinaryFloatText.Format(F16, new BigInteger(pattern | sign));
                Assert.True(BinaryFloatText.TryParse(F16, text, MidpointRounding.ToEven, out BigInteger back));
                Assert.Equal(new BigInteger(pattern | sign), back);
                if (pattern != 0)
                {
                    Assert.Equal(RuntimeDigits(h.ToString(CultureInfo.InvariantCulture)), BinaryFloatText.ShortestDigits(F16, F16.Unpack(new BigInteger(pattern))));
                }
            }
        }
    }

    [Theory]
    [InlineData(0.0, "0")]
    [InlineData(-0.0, "-0")]
    [InlineData(1.0, "1")]
    [InlineData(-1.5, "-1.5")]
    [InlineData(0.1, "0.1")]
    [InlineData(100.0, "100")]
    [InlineData(123.456, "123.456")]
    [InlineData(0.00001, "0.00001")]
    [InlineData(0.000001, "1e-6")]
    [InlineData(1.5e-7, "1.5e-7")]
    [InlineData(1e20, "100000000000000000000")]
    [InlineData(1.5e20, "150000000000000000000")]
    [InlineData(1e21, "1e+21")]
    [InlineData(1.2345e21, "1.2345e+21")]
    [InlineData(5e-324, "5e-324")]
    [InlineData(1.7976931348623157e308, "1.7976931348623157e+308")]
    [InlineData(double.PositiveInfinity, "Infinity")]
    [InlineData(double.NegativeInfinity, "-Infinity")]
    [InlineData(double.NaN, "NaN")]
    public void Canonical_text_follows_the_spec(double value, string expected)
    {
        Assert.Equal(expected, BinaryFloatText.Format(F64, Bits(value)));
    }

    [Fact]
    public void Formatting_then_parsing_returns_the_same_bits_and_parsing_matches_double_Parse()
    {
        var random = new Random(32);
        for (int i = 0; i < RandomCount; i++)
        {
            double d = RandomDouble(random);
            if (double.IsNaN(d))
            {
                continue;
            }

            string text = BinaryFloatText.Format(F64, Bits(d));
            Assert.True(BinaryFloatText.TryParse(F64, text, MidpointRounding.ToEven, out BigInteger back), text);
            AssertSame(d, back, text);
        }
    }

    [Fact]
    public void Decimal_parsing_is_correctly_rounded_like_double_Parse_and_float_Parse()
    {
        var random = new Random(33);
        var chars = new char[64];
        for (int i = 0; i < RandomCount; i++)
        {
            int digits = random.Next(1, 40);
            for (int j = 0; j < digits; j++)
            {
                chars[j] = (char)('0' + random.Next(10));
            }

            string mantissa = new(chars, 0, digits);
            int point = random.Next(digits + 1);
            string withPoint = mantissa[..point] + "." + mantissa[point..];
            if (withPoint == ".")
            {
                continue;
            }

            int exponent = random.Next(-360, 330);
            string text = (random.Next(2) == 0 ? "-" : string.Empty) + withPoint + "e" + exponent.ToString(CultureInfo.InvariantCulture);
            AssertSame(double.Parse(text, CultureInfo.InvariantCulture), Parse(F64, text), text);
            AssertSame(float.Parse(text, CultureInfo.InvariantCulture), Parse(F32, text), text);
        }

        // Halfway cases: the exact decimal midpoints between adjacent doubles.
        for (int i = 0; i < 2000; i++)
        {
            double d = Math.Abs(RandomDouble(random));
            if (!double.IsFinite(d) || d == double.MaxValue)
            {
                continue;
            }

            string midpoint = ExactDecimal(Bits(d), Bits(Math.BitIncrement(d)));
            AssertSame(double.Parse(midpoint, CultureInfo.InvariantCulture), Parse(F64, midpoint), midpoint);
        }
    }

    /// <summary>The exact decimal text of the midpoint of two adjacent positive doubles.</summary>
    private static string ExactDecimal(BigInteger a, BigInteger b)
    {
        FloatParts x = F64.Unpack(a);
        FloatParts y = F64.Unpack(b);
        long e = Math.Min(x.Exponent, y.Exponent) - 1;
        BigInteger sum = (x.Significand << (int)(x.Exponent - e - 1)) + (y.Significand << (int)(y.Exponent - e - 1));
        // value = sum × 2^e
        if (e >= 0)
        {
            return (sum << (int)e).ToString(CultureInfo.InvariantCulture);
        }

        BigInteger scaled = sum * BigInteger.Pow(5, (int)-e); // value = scaled × 10^e
        string digits = scaled.ToString(CultureInfo.InvariantCulture);
        return digits + "e" + e.ToString(CultureInfo.InvariantCulture);
    }

    private static BigInteger Parse(BinaryFloatFormat format, string text)
    {
        Assert.True(BinaryFloatText.TryParse(format, text, MidpointRounding.ToEven, out BigInteger bits), text);
        return bits;
    }

    [Theory]
    [InlineData("0x1.8p+1", 3.0)]
    [InlineData("0x1p-1074", 5e-324)]
    [InlineData("-0x1.fffffffffffffp+1023", -1.7976931348623157e308)]
    [InlineData("0X1P0", 1.0)]
    [InlineData("0x.8p1", 1.0)]
    [InlineData("0x10p-4", 1.0)]
    [InlineData("0x1p+1024", double.PositiveInfinity)]
    [InlineData("0x1p-1076", 0.0)]
    [InlineData("1E5", 100000.0)]
    [InlineData(".5", 0.5)]
    [InlineData("5.", 5.0)]
    [InlineData("007", 7.0)]
    [InlineData("1e999999999999999", double.PositiveInfinity)]
    [InlineData("-1e-999999999999999", -0.0)]
    [InlineData("-0", -0.0)]
    [InlineData("+1", 1.0)]
    [InlineData("+.5", 0.5)]
    [InlineData("+5.E+1", 50.0)]
    [InlineData("+0x1.8p+1", 3.0)]
    [InlineData("+0", 0.0)]
    public void Parsing_accepts_decimal_and_hexadecimal_forms(string text, double expected)
    {
        AssertSame(expected, Parse(F64, text), text);
    }

    [Theory]
    [InlineData("")]
    [InlineData("-")]
    [InlineData("+")]
    [InlineData("+-1")]
    [InlineData("-+1")]
    [InlineData("++1")]
    [InlineData("+NaN")]
    [InlineData("+NaN(0x1)")]
    [InlineData(" 1")]
    [InlineData("1 ")]
    [InlineData(".")]
    [InlineData("1e")]
    [InlineData("1e+")]
    [InlineData("e5")]
    [InlineData("1.2.3")]
    [InlineData("nan")]
    [InlineData("inf")]
    [InlineData("+Infinity")]
    [InlineData("0x")]
    [InlineData("0x1")]
    [InlineData("0x1.8")]
    [InlineData("0xp+1")]
    [InlineData("0x1g+1")]
    [InlineData("١")]
    [InlineData("NaN()")]
    [InlineData("sNaN(0x0)")]
    public void Parsing_rejects_malformed_text(string text)
    {
        Assert.False(BinaryFloatText.TryParse(F64, text, MidpointRounding.ToEven, out _));
    }

    [Theory]
    [InlineData(3.0, "0x1.8p+1")]
    [InlineData(1.0, "0x1p+0")]
    [InlineData(-0.0, "-0x0p+0")]
    [InlineData(5e-324, "0x1p-1074")]
    [InlineData(0.1, "0x1.999999999999ap-4")]
    [InlineData(double.NegativeInfinity, "-Infinity")]
    public void Hexadecimal_text_follows_IEEE_754_5_12_3(double value, string expected)
    {
        string text = BinaryFloatText.FormatHex(F64, Bits(value));
        Assert.Equal(expected, text);
        AssertSame(value, Parse(F64, text), text);
    }

    [Fact]
    public void NaN_hexadecimal_text_carries_sign_payload_and_signaling_and_parses_back()
    {
        BigInteger[] nans =
        [
            F64.DefaultNaN, new(0xFFF8_0000_0000_0000UL), new(0x7FF8_0000_0000_0123UL), new(0x7FF0_0000_0000_0001UL),
            new(0xFFF7_FFFF_FFFF_FFFFUL),
        ];
        Assert.Equal("NaN", BinaryFloatText.FormatHex(F64, nans[0]));
        Assert.Equal("-NaN(0x0)", BinaryFloatText.FormatHex(F64, nans[1]));
        Assert.Equal("NaN(0x123)", BinaryFloatText.FormatHex(F64, nans[2]));
        Assert.Equal("sNaN(0x1)", BinaryFloatText.FormatHex(F64, nans[3]));
        Assert.Equal("-sNaN(0x7ffffffffffff)", BinaryFloatText.FormatHex(F64, nans[4]));
        foreach (BigInteger nan in nans)
        {
            Assert.Equal("NaN", BinaryFloatText.Format(F64, nan));
            Assert.Equal(nan, Parse(F64, BinaryFloatText.FormatHex(F64, nan)));
        }
    }

    [Fact]
    public void Hexadecimal_text_round_trips_every_shape_of_double()
    {
        var random = new Random(34);
        for (int i = 0; i < RandomCount; i++)
        {
            BigInteger bits = new((ulong)random.NextInt64() ^ ((ulong)random.Next(2) << 63));
            Assert.Equal(bits, Parse(F64, BinaryFloatText.FormatHex(F64, bits)));
        }
    }
}
