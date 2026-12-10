using System.Numerics;
using System.Text;
using Crossdock.Infrastructure.Types;

namespace Crossdock.Tests.Types;

/// <summary>Reference values for <see cref="UInt256Tests"/> and <see cref="Int256Tests"/>: every expectation comes from <see cref="BigInteger"/>.</summary>
internal static class WideIntegerTestData
{
    public static readonly BigInteger TwoPow128 = BigInteger.One << 128;
    public static readonly BigInteger TwoPow255 = BigInteger.One << 255;
    public static readonly BigInteger TwoPow256 = BigInteger.One << 256;
    public static readonly BigInteger Mask128 = TwoPow128 - 1;

    public const int Iterations = 3000;

    public static BigInteger WrapUnsigned(BigInteger value)
    {
        BigInteger r = BigInteger.Remainder(value, TwoPow256);
        return r.Sign < 0 ? r + TwoPow256 : r;
    }

    public static BigInteger WrapSigned(BigInteger value)
    {
        BigInteger r = WrapUnsigned(value);
        return r >= TwoPow255 ? r - TwoPow256 : r;
    }

    /// <summary>A pseudo-random value in [0, 2^256): random widths, values near powers of two and runs of ones, so carries cross every 64-bit limb.</summary>
    public static BigInteger RandomUnsigned(Random random)
    {
        int kind = random.Next(10);
        if (kind == 0)
        {
            return WrapUnsigned((BigInteger.One << random.Next(257)) + random.Next(-2, 3));
        }

        if (kind == 1)
        {
            int high = random.Next(1, 257);
            int low = random.Next(high);
            return ((BigInteger.One << high) - 1) ^ ((BigInteger.One << low) - 1);
        }

        int bits = kind switch
        {
            2 => random.Next(0, 65),
            3 => random.Next(64, 130),
            _ => random.Next(0, 257),
        };
        byte[] bytes = new byte[33];
        random.NextBytes(bytes);
        bytes[32] = 0;
        return new BigInteger(bytes, isUnsigned: true) & ((BigInteger.One << bits) - 1);
    }

    public static BigInteger RandomSigned(Random random) => WrapSigned(RandomUnsigned(random) - (random.Next(2) == 0 ? 0 : TwoPow255));

    public static IEnumerable<BigInteger> EdgeUnsigned()
    {
        yield return 0;
        yield return 1;
        yield return 2;
        yield return 3;
        yield return 10;
        foreach (int k in new[] { 8, 63, 64, 65, 96, 127, 128, 129, 191, 192, 193, 254, 255 })
        {
            yield return (BigInteger.One << k) - 1;
            yield return BigInteger.One << k;
            yield return (BigInteger.One << k) + 1;
        }

        yield return TwoPow256 - 2;
        yield return TwoPow256 - 1;
    }

    public static IEnumerable<BigInteger> EdgeSigned()
    {
        foreach (BigInteger v in EdgeUnsigned())
        {
            yield return WrapSigned(v);
            yield return WrapSigned(-v);
        }
    }

    public static UInt256 U(BigInteger value) => new((UInt128)(value >> 128), (UInt128)(value & Mask128));

    public static BigInteger Big(UInt256 value) => ((BigInteger)(UInt128)(value >> 128) << 128) | (UInt128)value;

    public static Int256 S(BigInteger value)
    {
        BigInteger pattern = WrapUnsigned(value);
        return new Int256((UInt128)(pattern >> 128), (UInt128)(pattern & Mask128));
    }

    public static BigInteger Big(Int256 value) => WrapSigned(Big((UInt256)value));

    /// <summary>Checks that <paramref name="actual"/> is a correctly rounded (nearest, ties to even) binary value for the exact integer <paramref name="exact"/>.</summary>
    public static void AssertNearestEven<T>(BigInteger exact, T actual)
        where T : IBinaryFloatingPointIeee754<T>, IMinMaxValue<T>
    {
        BigInteger magnitude = BigInteger.Abs(exact);
        T absolute = T.Abs(actual);
        if (T.IsInfinity(absolute))
        {
            // Overflow: the value is at least MaxValue + half an ulp of MaxValue.
            T max = T.MaxValue;
            BigInteger maxBig = BigInteger.CreateChecked(max);
            BigInteger ulp = maxBig - BigInteger.CreateChecked(T.BitDecrement(max));
            Assert.True(2 * magnitude >= 2 * maxBig + ulp, $"{exact} overflowed but should not");
            return;
        }

        Assert.Equal(exact.Sign < 0 && exact != 0, T.IsNegative(actual) && !T.IsZero(actual));
        BigInteger value = BigInteger.CreateChecked(absolute);
        T up = T.BitIncrement(absolute);
        T down = T.BitDecrement(absolute);
        BigInteger distance = BigInteger.Abs(magnitude - value);
        if (T.IsFinite(up))
        {
            BigInteger upDistance = BigInteger.Abs(BigInteger.CreateChecked(up) - magnitude);
            Assert.True(distance <= upDistance, $"{exact}: {absolute} is not nearest (up)");
            if (distance == upDistance)
            {
                AssertEvenSignificand(absolute);
            }
        }

        if (T.IsPositive(down) && !T.IsZero(absolute))
        {
            BigInteger downDistance = BigInteger.Abs(magnitude - BigInteger.CreateChecked(down));
            Assert.True(distance <= downDistance, $"{exact}: {absolute} is not nearest (down)");
            if (distance == downDistance)
            {
                AssertEvenSignificand(absolute);
            }
        }
    }

    private static void AssertEvenSignificand<T>(T value)
        where T : IBinaryFloatingPointIeee754<T>, IMinMaxValue<T>
    {
        Span<byte> significand = stackalloc byte[value.GetSignificandByteCount()];
        value.WriteSignificandLittleEndian(significand);
        Assert.Equal(0, significand[0] & 1);
    }

    public static T CheckedSum<T>(ReadOnlySpan<T> values)
        where T : IBinaryInteger<T>
    {
        T total = T.Zero;
        foreach (T v in values)
        {
            total = checked(total + v);
        }

        return total;
    }

    public static T Factorial<T>(int n)
        where T : IBinaryInteger<T>
    {
        T result = T.One;
        for (int i = 2; i <= n; i++)
        {
            result = checked(result * T.CreateChecked(i));
        }

        return result;
    }

    public static bool TryReadBigEndian<T>(ReadOnlySpan<byte> source, bool isUnsigned, out T value)
        where T : IBinaryInteger<T> => T.TryReadBigEndian(source, isUnsigned, out value);

    public static bool TryReadLittleEndian<T>(ReadOnlySpan<byte> source, bool isUnsigned, out T value)
        where T : IBinaryInteger<T> => T.TryReadLittleEndian(source, isUnsigned, out value);

    public static long AllocatedBytes(Action action)
    {
        for (int i = 0; i < 200; i++)
        {
            action();
        }

        long before = GC.GetAllocatedBytesForCurrentThread();
        action();
        return GC.GetAllocatedBytesForCurrentThread() - before;
    }
}

public class UInt256Tests
{
    private static readonly BigInteger Max = WideIntegerTestData.TwoPow256 - 1;

    private static IEnumerable<(BigInteger A, BigInteger B)> Pairs(int seed)
    {
        var random = new Random(seed);
        List<BigInteger> edges = WideIntegerTestData.EdgeUnsigned().ToList();
        foreach (BigInteger a in edges)
        {
            foreach (BigInteger b in edges)
            {
                yield return (a, b);
            }
        }

        for (int i = 0; i < WideIntegerTestData.Iterations; i++)
        {
            yield return (WideIntegerTestData.RandomUnsigned(random), WideIntegerTestData.RandomUnsigned(random));
        }
    }

    private static UInt256 U(BigInteger v) => WideIntegerTestData.U(v);

    private static BigInteger Big(UInt256 v) => WideIntegerTestData.Big(v);

    private static void AssertChecked(BigInteger exact, Func<UInt256> operation)
    {
        if (exact.Sign >= 0 && exact <= Max)
        {
            Assert.Equal(exact, Big(operation()));
        }
        else
        {
            Assert.Throws<OverflowException>(() => operation());
        }
    }

    [Fact]
    public void The_constants_are_the_type_range()
    {
        Assert.Equal(BigInteger.Zero, Big(UInt256.MinValue));
        Assert.Equal(Max, Big(UInt256.MaxValue));
        Assert.Equal(BigInteger.One, Big(UInt256.One));
        Assert.Equal(BigInteger.Zero, Big(UInt256.Zero));
        Assert.Equal("115792089237316195423570985008687907853269984665640564039457584007913129639935", UInt256.MaxValue.ToString());
    }

    [Fact]
    public void Addition_and_subtraction_wrap_and_checked_forms_throw_exactly_on_overflow()
    {
        foreach ((BigInteger a, BigInteger b) in Pairs(23))
        {
            UInt256 x = U(a), y = U(b);
            Assert.Equal(WideIntegerTestData.WrapUnsigned(a + b), Big(x + y));
            Assert.Equal(WideIntegerTestData.WrapUnsigned(a - b), Big(x - y));
            AssertChecked(a + b, () => checked(x + y));
            AssertChecked(a - b, () => checked(x - y));
        }
    }

    [Fact]
    public void Multiplication_wraps_and_the_checked_form_throws_exactly_on_overflow()
    {
        foreach ((BigInteger a, BigInteger b) in Pairs(24))
        {
            UInt256 x = U(a), y = U(b);
            Assert.Equal(WideIntegerTestData.WrapUnsigned(a * b), Big(x * y));
            AssertChecked(a * b, () => checked(x * y));
        }
    }

    [Fact]
    public void Division_and_remainder_match_big_integer()
    {
        foreach ((BigInteger a, BigInteger b) in Pairs(25))
        {
            UInt256 x = U(a), y = U(b);
            if (b.IsZero)
            {
                Assert.Throws<DivideByZeroException>(() => x / y);
                Assert.Throws<DivideByZeroException>(() => x % y);
                Assert.Throws<DivideByZeroException>(() => UInt256.DivRem(x, y));
                continue;
            }

            Assert.Equal(a / b, Big(x / y));
            Assert.Equal(a % b, Big(x % y));
            (UInt256 q, UInt256 r) = UInt256.DivRem(x, y);
            Assert.Equal(a / b, Big(q));
            Assert.Equal(a % b, Big(r));
        }
    }

    [Fact]
    public void Bitwise_shift_and_rotate_operators_match_big_integer()
    {
        var random = new Random(26);
        foreach ((BigInteger a, BigInteger b) in Pairs(27))
        {
            UInt256 x = U(a), y = U(b);
            Assert.Equal(a & b, Big(x & y));
            Assert.Equal(a | b, Big(x | y));
            Assert.Equal(a ^ b, Big(x ^ y));
            Assert.Equal(Max ^ a, Big(~x));

            int shift = random.Next(-300, 600);
            int s = shift & 255;
            Assert.Equal(WideIntegerTestData.WrapUnsigned(a << s), Big(x << shift));
            Assert.Equal(a >> s, Big(x >> shift));
            Assert.Equal(a >> s, Big(x >>> shift));
            Assert.Equal(WideIntegerTestData.WrapUnsigned((a << s) | (a >> (256 - s))), Big(UInt256.RotateLeft(x, shift)));
            Assert.Equal(WideIntegerTestData.WrapUnsigned((a >> s) | (a << (256 - s))), Big(UInt256.RotateRight(x, shift)));
        }
    }

    [Fact]
    public void Shift_counts_are_masked_to_eight_bits_as_dotnet_masks_them()
    {
        UInt256 one = UInt256.One;
        Assert.Equal(one, one << 256);
        Assert.Equal(one << 1, one << 257);
        Assert.Equal(one << 255, one << -1);
        Assert.Equal(UInt256.MaxValue, UInt256.MaxValue >> 256);
    }

    [Fact]
    public void Comparison_and_bit_counts_match_big_integer()
    {
        foreach ((BigInteger a, BigInteger b) in Pairs(28))
        {
            UInt256 x = U(a), y = U(b);
            Assert.Equal(a.CompareTo(b), x.CompareTo(y));
            Assert.Equal(a < b, x < y);
            Assert.Equal(a <= b, x <= y);
            Assert.Equal(a > b, x > y);
            Assert.Equal(a >= b, x >= y);
            Assert.Equal(a == b, x == y);
            Assert.Equal(a != b, x != y);
            Assert.Equal(a == b, x.Equals(y));
            if (a == b)
            {
                Assert.Equal(x.GetHashCode(), y.GetHashCode());
            }

            long bitLength = (long)a.GetBitLength();
            Assert.Equal((BigInteger)(256 - bitLength), Big(UInt256.LeadingZeroCount(x)));
            Assert.Equal(a.IsZero ? 256 : (BigInteger)(long)BigInteger.TrailingZeroCount(a), Big(UInt256.TrailingZeroCount(x)));
            Assert.Equal((BigInteger)(long)BigInteger.PopCount(a), Big(UInt256.PopCount(x)));
            Assert.Equal(a.IsZero ? 0 : (BigInteger)(bitLength - 1), Big(UInt256.Log2(x)));
            Assert.Equal(!a.IsZero && a.IsPowerOfTwo, UInt256.IsPow2(x));
            Assert.Equal(a.IsEven, UInt256.IsEvenInteger(x));
            Assert.Equal(!a.IsEven, UInt256.IsOddInteger(x));
        }
    }

    [Fact]
    public void Operations_agree_with_uint128_where_both_types_hold_the_values()
    {
        var random = new Random(29);
        for (int i = 0; i < WideIntegerTestData.Iterations; i++)
        {
            UInt128 a = (UInt128)(WideIntegerTestData.RandomUnsigned(random) & WideIntegerTestData.Mask128);
            UInt128 b = (UInt128)(WideIntegerTestData.RandomUnsigned(random) & WideIntegerTestData.Mask128);
            UInt256 x = a, y = b;
            Assert.Equal(a.ToString(), x.ToString());
            Assert.Equal((UInt256)(a & b), x & y);
            Assert.Equal(a < b, x < y);
            if (b != 0)
            {
                Assert.Equal((UInt256)(a / b), x / y);
                Assert.Equal((UInt256)(a % b), x % y);
            }

            Assert.Equal((double)a, (double)x);
            Assert.Equal((float)a, (float)x);
            Assert.Equal((Half)a, (Half)x);
            Assert.Equal(UInt128.PopCount(a), (UInt128)UInt256.PopCount(x));
            Assert.Equal(UInt128.Log2(a), (UInt128)UInt256.Log2(x));
            Assert.Equal((ulong)a, (ulong)x);
            Assert.Equal((int)a, (int)x);
            Assert.Equal((short)a, (short)x);
        }
    }

    [Fact]
    public void Increment_decrement_and_negation_wrap_or_throw_when_checked()
    {
        Assert.Equal(UInt256.Zero, UInt256.MaxValue + UInt256.One);
        UInt256 max = UInt256.MaxValue;
        Assert.Equal(UInt256.Zero, ++max);
        UInt256 zero = UInt256.Zero;
        Assert.Equal(UInt256.MaxValue, --zero);
        Assert.Throws<OverflowException>(() =>
        {
            UInt256 v = UInt256.MaxValue;
            return checked(++v);
        });
        Assert.Throws<OverflowException>(() =>
        {
            UInt256 v = UInt256.Zero;
            return checked(--v);
        });
        Assert.Equal(UInt256.MaxValue, -UInt256.One);
        Assert.Equal(UInt256.Zero, checked(-UInt256.Zero));
        Assert.Throws<OverflowException>(() => checked(-UInt256.One));
    }

    [Fact]
    public void Number_functions_follow_uint128()
    {
        Assert.Equal((UInt256)5u, UInt256.Clamp(9u, 1u, 5u));
        Assert.Throws<ArgumentException>(() => UInt256.Clamp(1u, 5u, 1u));
        Assert.Equal((UInt256)7u, UInt256.Max(3u, 7u));
        Assert.Equal((UInt256)3u, UInt256.Min(3u, 7u));
        Assert.Equal(0, UInt256.Sign(UInt256.Zero));
        Assert.Equal(1, UInt256.Sign(UInt256.MaxValue));
        Assert.Equal(UInt256.Zero, UInt256.Log2(UInt256.Zero));
        Assert.Equal((UInt256)256u, UInt256.LeadingZeroCount(UInt256.Zero));
        Assert.Equal((UInt256)256u, UInt256.TrailingZeroCount(UInt256.Zero));
    }

    [Fact]
    public void Canonical_text_round_trips_through_utf16_and_utf8()
    {
        var random = new Random(30);
        Span<char> chars = stackalloc char[100];
        Span<byte> bytes = stackalloc byte[100];
        foreach (BigInteger a in WideIntegerTestData.EdgeUnsigned().Concat(Enumerable.Range(0, WideIntegerTestData.Iterations).Select(_ => WideIntegerTestData.RandomUnsigned(random))))
        {
            UInt256 x = U(a);
            string expected = a.ToString();
            Assert.Equal(expected, x.ToString());
            Assert.Equal(expected, x.ToString(null, null));
            Assert.Equal(expected, $"{x}");
            Assert.True(x.TryFormat(chars, out int charsWritten));
            Assert.Equal(expected, new string(chars[..charsWritten]));
            Assert.True(x.TryFormat(bytes, out int bytesWritten));
            Assert.Equal(expected, Encoding.UTF8.GetString(bytes[..bytesWritten]));
            Assert.Equal(x, UInt256.Parse(expected));
            Assert.Equal(x, UInt256.Parse(Encoding.UTF8.GetBytes(expected)));
            Assert.True(UInt256.TryParse(expected, out UInt256 parsed));
            Assert.Equal(x, parsed);
        }
    }

    [Fact]
    public void Formatting_reports_a_short_destination_and_rejects_format_strings()
    {
        UInt256 x = 12345u;
        Span<char> small = stackalloc char[4];
        Assert.False(x.TryFormat(small, out int written));
        Assert.Equal(0, written);
        Span<char> exact = stackalloc char[5];
        Assert.True(x.TryFormat(exact, out written));
        Assert.Equal(5, written);
        Assert.Throws<FormatException>(() => x.ToString("X", null));
        Assert.Throws<FormatException>(() => x.ToString("D", null));
        Assert.Equal("12345", x.ToString("", System.Globalization.CultureInfo.GetCultureInfo("de-DE")));
    }

    [Theory]
    [InlineData("")]
    [InlineData("-")]
    [InlineData(" 1")]
    [InlineData("1 ")]
    [InlineData("+1")]
    [InlineData("01")]
    [InlineData("00")]
    [InlineData("-0")]
    [InlineData("1.0")]
    [InlineData("1e3")]
    [InlineData("0x10")]
    [InlineData("1_000")]
    [InlineData("1,000")]
    [InlineData("١")]
    public void Parsing_rejects_text_that_is_not_canonical(string text)
    {
        Assert.Throws<FormatException>(() => UInt256.Parse(text));
        Assert.False(UInt256.TryParse(text, out _));
        Assert.False(UInt256.TryParse(Encoding.UTF8.GetBytes(text), out _));
    }

    [Theory]
    [InlineData("115792089237316195423570985008687907853269984665640564039457584007913129639936")]
    [InlineData("200000000000000000000000000000000000000000000000000000000000000000000000000000")]
    [InlineData("1000000000000000000000000000000000000000000000000000000000000000000000000000000000")]
    [InlineData("-1")]
    public void Parsing_out_of_range_text_overflows(string text)
    {
        Assert.Throws<OverflowException>(() => UInt256.Parse(text));
        Assert.False(UInt256.TryParse(text, out UInt256 result));
        Assert.Equal(UInt256.Zero, result);
        Assert.Throws<OverflowException>(() => UInt256.Parse(Encoding.UTF8.GetBytes(text)));
    }

    [Fact]
    public void Parsing_null_throws_or_returns_false()
    {
        Assert.Throws<ArgumentNullException>(() => UInt256.Parse((string)null!));
        Assert.False(UInt256.TryParse((string?)null, out _));
    }

    [Fact]
    public void Formatting_and_parsing_spans_do_not_allocate()
    {
        UInt256 value = UInt256.MaxValue;
        char[] chars = new char[100];
        byte[] bytes = new byte[100];
        value.TryFormat(chars, out int charCount);
        value.TryFormat(bytes, out int byteCount);
        Assert.Equal(0, WideIntegerTestData.AllocatedBytes(() => value.TryFormat(chars.AsSpan(), out _)));
        Assert.Equal(0, WideIntegerTestData.AllocatedBytes(() => value.TryFormat(bytes.AsSpan(), out _)));
        Assert.Equal(0, WideIntegerTestData.AllocatedBytes(() => UInt256.TryParse(chars.AsSpan(0, charCount), out _)));
        Assert.Equal(0, WideIntegerTestData.AllocatedBytes(() => UInt256.TryParse(bytes.AsSpan(0, byteCount), out _)));
    }

    [Fact]
    public void Conversion_to_binary_floating_point_is_correctly_rounded()
    {
        var random = new Random(31);
        var values = WideIntegerTestData.EdgeUnsigned().Concat(Enumerable.Range(0, WideIntegerTestData.Iterations).Select(_ => WideIntegerTestData.RandomUnsigned(random))).ToList();

        // Ties and near-ties at each precision: k-bit significand, then the half-way bit, then optional sticky bits.
        foreach (int precision in new[] { 11, 24, 53 })
        {
            foreach (int top in new[] { precision + 1, 64, 100, 128, 200, 256 })
            {
                BigInteger @base = BigInteger.One << (top - 1);
                BigInteger half = BigInteger.One << (top - precision - 1);
                values.Add(@base + half);
                values.Add(@base + (3 * half));
                values.Add(@base + half + 1);
                values.Add(@base + half - 1);
                values.Add(@base + (3 * half) - 1);
            }
        }

        foreach (BigInteger a in values.Where(v => v.Sign >= 0 && v <= Max))
        {
            UInt256 x = U(a);
            WideIntegerTestData.AssertNearestEven(a, (double)x);
            WideIntegerTestData.AssertNearestEven(a, (float)x);
            WideIntegerTestData.AssertNearestEven(a, (Half)x);
        }

        Assert.Equal(Math.ScaleB(1.0, 256), (double)UInt256.MaxValue);
        Assert.Equal(float.PositiveInfinity, (float)UInt256.MaxValue);
        Assert.Equal(Half.PositiveInfinity, (Half)(UInt256)65520u);
        Assert.Equal(Half.MaxValue, (Half)(UInt256)65519u);
        BigInteger floatHalfway = (BigInteger.One << 128) - (BigInteger.One << 103);
        Assert.Equal(float.PositiveInfinity, (float)U(floatHalfway));
        Assert.Equal(float.MaxValue, (float)U(floatHalfway - 1));
    }

    [Fact]
    public void Conversion_from_binary_floating_point_truncates_and_saturates_like_uint128()
    {
        var random = new Random(32);
        for (int i = 0; i < WideIntegerTestData.Iterations; i++)
        {
            double d = Math.ScaleB(random.NextDouble(), random.Next(-5, 262));
            BigInteger exact = new BigInteger(Math.Truncate(d));
            if (exact < WideIntegerTestData.TwoPow256)
            {
                Assert.Equal(exact, Big((UInt256)d));
                Assert.Equal(exact, Big(checked((UInt256)d)));
                Assert.Equal(exact, Big(UInt256.CreateChecked(d)));
            }
            else
            {
                Assert.Equal(UInt256.MaxValue, (UInt256)d);
                Assert.Throws<OverflowException>(() => checked((UInt256)d));
            }

            if (d < Math.ScaleB(1.0, 128))
            {
                Assert.Equal((UInt256)(UInt128)d, (UInt256)d);
            }
        }

        foreach (double d in new[] { double.NaN, double.NegativeInfinity, -1.0, -0.5, -0.0, 0.0, 0.99, double.Epsilon })
        {
            Assert.Equal((UInt256)(UInt128)d, (UInt256)d);
            Assert.Equal((UInt256)UInt128.CreateSaturating(d), UInt256.CreateSaturating(d));
            Assert.Equal((UInt256)UInt128.CreateTruncating(d), UInt256.CreateTruncating(d));
            bool referenceThrows = Throws(() => _ = checked((UInt128)d));
            Assert.Equal(referenceThrows, Throws(() => _ = checked((UInt256)d)));
        }

        Assert.Equal(UInt256.MaxValue, (UInt256)double.PositiveInfinity);
        Assert.Equal(UInt256.MaxValue, (UInt256)Math.ScaleB(1.0, 256));
        Assert.Equal(U(BigInteger.One << 255), (UInt256)Math.ScaleB(1.0, 255));
        Assert.Throws<OverflowException>(() => checked((UInt256)Math.ScaleB(1.0, 256)));
        Assert.Equal((UInt256)65504u, (UInt256)Half.MaxValue);
        Assert.Equal(U(new BigInteger(float.MaxValue)), (UInt256)float.MaxValue);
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
    public void Conversion_with_decimal_is_exact_or_throws()
    {
        Assert.Equal((UInt256)12u, (UInt256)12.99m);
        Assert.Equal(UInt256.Zero, (UInt256)(-0.5m));
        Assert.Throws<OverflowException>(() => (UInt256)(-1.5m));
        Assert.Equal(U(new BigInteger(decimal.MaxValue)), (UInt256)decimal.MaxValue);
        Assert.Equal(decimal.MaxValue, (decimal)U(new BigInteger(decimal.MaxValue)));
        Assert.Equal(123456789012345678901234567m, (decimal)U(BigInteger.Parse("123456789012345678901234567")));
        Assert.Throws<OverflowException>(() => (decimal)U(new BigInteger(decimal.MaxValue) + 1));
        Assert.Equal(decimal.MaxValue, decimal.CreateSaturating(UInt256.MaxValue));
        Assert.Equal(decimal.MaxValue, decimal.CreateTruncating(UInt256.MaxValue));
        Assert.Throws<OverflowException>(() => decimal.CreateChecked(UInt256.MaxValue));
        Assert.Equal(UInt256.Zero, UInt256.CreateSaturating(-1.5m));
        Assert.Equal(UInt256.Zero, UInt256.CreateTruncating(-1.5m));
        Assert.Throws<OverflowException>(() => UInt256.CreateChecked(-1.5m));
    }

    [Fact]
    public void Conversion_with_big_integer_is_exact_or_throws()
    {
        var random = new Random(33);
        for (int i = 0; i < WideIntegerTestData.Iterations; i++)
        {
            BigInteger a = WideIntegerTestData.RandomUnsigned(random);
            Assert.Equal(a, (BigInteger)U(a));
            Assert.Equal(U(a), (UInt256)a);
            Assert.Equal(a, BigInteger.CreateChecked(U(a)));
        }

        Assert.Throws<OverflowException>(() => (UInt256)WideIntegerTestData.TwoPow256);
        Assert.Throws<OverflowException>(() => (UInt256)BigInteger.MinusOne);
        Assert.Equal(UInt256.MaxValue, UInt256.CreateTruncating(BigInteger.MinusOne));
        Assert.Equal(UInt256.Zero, UInt256.CreateTruncating(WideIntegerTestData.TwoPow256));
        Assert.Equal(UInt256.MaxValue, UInt256.CreateSaturating(WideIntegerTestData.TwoPow256));
        Assert.Equal(UInt256.Zero, UInt256.CreateSaturating(BigInteger.MinusOne));
    }

    [Fact]
    public void Conversion_with_primitive_integers_mirrors_uint128()
    {
        var random = new Random(34);
        foreach (BigInteger a in WideIntegerTestData.EdgeUnsigned().Concat(Enumerable.Range(0, 500).Select(_ => WideIntegerTestData.RandomUnsigned(random))))
        {
            UInt256 x = U(a);
            UInt128 low = (UInt128)(a & WideIntegerTestData.Mask128);
            Assert.Equal((byte)low, (byte)x);
            Assert.Equal((sbyte)low, (sbyte)x);
            Assert.Equal((char)low, (char)x);
            Assert.Equal((uint)low, (uint)x);
            Assert.Equal((long)low, (long)x);
            Assert.Equal((nint)low, (nint)x);
            Assert.Equal((Int128)low, (Int128)x);
            Assert.Equal(low, (UInt128)x);
            Assert.Equal(int.CreateTruncating(low), int.CreateTruncating(x));
            Assert.Equal(a > int.MaxValue ? int.MaxValue : (int)a, int.CreateSaturating(x));
            Assert.Equal(a > ulong.MaxValue ? ulong.MaxValue : (ulong)a, ulong.CreateSaturating(x));
            if (a <= long.MaxValue)
            {
                Assert.Equal((long)a, checked((long)x));
                Assert.Equal((long)a, long.CreateChecked(x));
            }
            else
            {
                Assert.Throws<OverflowException>(() => checked((long)x));
                Assert.Throws<OverflowException>(() => long.CreateChecked(x));
            }
        }

        Assert.Equal(UInt256.MaxValue, (UInt256)(-1));
        Assert.Equal(UInt256.MaxValue, (UInt256)(Int128)(-1));
        Assert.Throws<OverflowException>(() => checked((UInt256)(-1)));
        Assert.Throws<OverflowException>(() => checked((UInt256)(sbyte)-1));
        Assert.Equal(UInt256.MaxValue, UInt256.CreateTruncating((sbyte)-1));
        Assert.Equal(UInt256.Zero, UInt256.CreateSaturating((short)-1));
        Assert.Throws<OverflowException>(() => UInt256.CreateChecked(-1L));
        Assert.Equal((UInt256)ulong.MaxValue, UInt256.CreateChecked(ulong.MaxValue));
        Assert.Equal((UInt256)'z', UInt256.CreateChecked('z'));
        Assert.Equal((UInt256)UInt128.MaxValue, (UInt256)UInt128.MaxValue);
    }

    [Fact]
    public void Generic_math_works_through_ibinaryinteger()
    {
        Assert.Equal(Factorial(57), Big(WideIntegerTestData.Factorial<UInt256>(57)));
        Assert.Throws<OverflowException>(() => WideIntegerTestData.Factorial<UInt256>(58));
        UInt256[] values = [UInt256.MaxValue - (UInt256)2u, UInt256.One, UInt256.One];
        Assert.Equal(UInt256.MaxValue, WideIntegerTestData.CheckedSum<UInt256>(values));
        values[2] = (UInt256)2u;
        Assert.Throws<OverflowException>(() => WideIntegerTestData.CheckedSum<UInt256>(values));
        Assert.Equal((UInt256)42u, Parse<UInt256>("42"));
        Assert.Equal(UInt256.MaxValue, AllBitsSet<UInt256>());
        Assert.Equal(UInt256.One, MultiplicativeIdentity<UInt256>());
        Assert.Equal(UInt256.Zero, AdditiveIdentity<UInt256>());
    }

    private static T Parse<T>(string s)
        where T : INumber<T> => T.Parse(s, System.Globalization.NumberStyles.Integer, null);

    private static T AllBitsSet<T>()
        where T : IBinaryNumber<T> => T.AllBitsSet;

    private static T MultiplicativeIdentity<T>()
        where T : INumber<T> => T.MultiplicativeIdentity;

    private static T AdditiveIdentity<T>()
        where T : INumber<T> => T.AdditiveIdentity;

    private static BigInteger Factorial(int n)
    {
        BigInteger r = 1;
        for (int i = 2; i <= n; i++)
        {
            r *= i;
        }

        return r;
    }

    [Fact]
    public void Writing_bytes_gives_the_32_byte_pattern_in_either_order()
    {
        var random = new Random(35);
        for (int i = 0; i < 500; i++)
        {
            BigInteger a = WideIntegerTestData.RandomUnsigned(random);
            IBinaryInteger<UInt256> x = U(a);
            byte[] little = new byte[32];
            byte[] big = new byte[32];
            Assert.Equal(32, x.GetByteCount());
            Assert.Equal(32, x.WriteLittleEndian(little));
            Assert.Equal(32, x.WriteBigEndian(big));
            byte[] expected = new byte[32];
            a.TryWriteBytes(expected, out _, isUnsigned: true, isBigEndian: false);
            Assert.Equal(expected, little);
            Assert.Equal(expected.Reverse().ToArray(), big);
            Assert.Equal((int)a.GetBitLength(), x.GetShortestBitLength());
            Assert.False(x.TryWriteLittleEndian(new byte[31], out int written));
            Assert.Equal(0, written);
        }
    }

    [Fact]
    public void Reading_bytes_accepts_exactly_the_values_in_range_as_uint128_does()
    {
        var random = new Random(36);
        for (int i = 0; i < 4000; i++)
        {
            int length = random.Next(0, 41);
            byte[] bytes = new byte[length];
            random.NextBytes(bytes);
            int pad = random.Next(4);
            for (int p = 0; p < Math.Min(pad * 3, length); p++)
            {
                bytes[p] = random.Next(2) == 0 ? (byte)0x00 : (byte)0xFF;
            }

            bool isUnsigned = random.Next(2) == 0;
            BigInteger big = length == 0 ? 0 : new BigInteger(bytes, isUnsigned, isBigEndian: true);
            bool fits = big.Sign >= 0 && big <= Max;
            Assert.Equal(fits, WideIntegerTestData.TryReadBigEndian(bytes, isUnsigned, out UInt256 fromBig));
            if (fits)
            {
                Assert.Equal(big, Big(fromBig));
            }

            byte[] reversed = bytes.Reverse().ToArray();
            Assert.Equal(fits, WideIntegerTestData.TryReadLittleEndian(reversed, isUnsigned, out UInt256 fromLittle));
            if (fits)
            {
                Assert.Equal(big, Big(fromLittle));
            }

            // The same rule, checked on UInt128 for the bytes UInt128 can see, so the semantics match the BCL's.
            byte[] narrow = bytes.Length > 20 ? bytes[..20] : bytes;
            BigInteger narrowBig = narrow.Length == 0 ? 0 : new BigInteger(narrow, isUnsigned, isBigEndian: true);
            Assert.Equal(narrowBig.Sign >= 0 && narrowBig < WideIntegerTestData.TwoPow128, WideIntegerTestData.TryReadBigEndian(narrow, isUnsigned, out UInt128 _));
        }
    }

    [Fact]
    public void Generic_creation_routes_through_the_other_types_hooks()
    {
        Assert.Equal((Int128)5, Int128.CreateChecked((UInt256)5u));
        Assert.Equal(Int128.MaxValue, Int128.CreateSaturating(UInt256.MaxValue));
        Assert.Equal((Int128)(-1), Int128.CreateTruncating(UInt256.MaxValue));
        Assert.Equal(Math.ScaleB(1.0, 256), double.CreateChecked(UInt256.MaxValue));
        Assert.Throws<NotSupportedException>(() => UInt256.CreateChecked(new Complex(1, 0)));
        Assert.Equal(Int256.MaxValue, Int256.CreateSaturating(UInt256.MaxValue));
        Assert.Equal((Int256)(-1), Int256.CreateTruncating(UInt256.MaxValue));
        Assert.Throws<OverflowException>(() => Int256.CreateChecked(UInt256.MaxValue));
    }
}
