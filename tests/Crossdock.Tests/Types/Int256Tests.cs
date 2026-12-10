using System.Numerics;
using System.Text;
using Crossdock.Infrastructure.Types;

namespace Crossdock.Tests.Types;

public class Int256Tests
{
    private static readonly BigInteger Min = -WideIntegerTestData.TwoPow255;
    private static readonly BigInteger Max = WideIntegerTestData.TwoPow255 - 1;

    private static IEnumerable<(BigInteger A, BigInteger B)> Pairs(int seed)
    {
        var random = new Random(seed);
        List<BigInteger> edges = WideIntegerTestData.EdgeSigned().Distinct().ToList();
        foreach (BigInteger a in edges)
        {
            foreach (BigInteger b in edges)
            {
                yield return (a, b);
            }
        }

        for (int i = 0; i < WideIntegerTestData.Iterations; i++)
        {
            yield return (WideIntegerTestData.RandomSigned(random), WideIntegerTestData.RandomSigned(random));
        }
    }

    private static Int256 S(BigInteger v) => WideIntegerTestData.S(v);

    private static BigInteger Big(Int256 v) => WideIntegerTestData.Big(v);

    private static bool InRange(BigInteger v) => v >= Min && v <= Max;

    private static void AssertChecked(BigInteger exact, Func<Int256> operation)
    {
        if (InRange(exact))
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
        Assert.Equal(Min, Big(Int256.MinValue));
        Assert.Equal(Max, Big(Int256.MaxValue));
        Assert.Equal(BigInteger.MinusOne, Big(Int256.NegativeOne));
        Assert.Equal(BigInteger.One, Big(Int256.One));
        Assert.Equal("57896044618658097711785492504343953926634992332820282019728792003956564819967", Int256.MaxValue.ToString());
        Assert.Equal("-57896044618658097711785492504343953926634992332820282019728792003956564819968", Int256.MinValue.ToString());
    }

    [Fact]
    public void Addition_and_subtraction_wrap_and_checked_forms_throw_exactly_on_overflow()
    {
        foreach ((BigInteger a, BigInteger b) in Pairs(41))
        {
            Int256 x = S(a), y = S(b);
            Assert.Equal(WideIntegerTestData.WrapSigned(a + b), Big(x + y));
            Assert.Equal(WideIntegerTestData.WrapSigned(a - b), Big(x - y));
            AssertChecked(a + b, () => checked(x + y));
            AssertChecked(a - b, () => checked(x - y));
        }
    }

    [Fact]
    public void Multiplication_wraps_and_the_checked_form_throws_exactly_on_overflow()
    {
        foreach ((BigInteger a, BigInteger b) in Pairs(42))
        {
            Int256 x = S(a), y = S(b);
            Assert.Equal(WideIntegerTestData.WrapSigned(a * b), Big(x * y));
            AssertChecked(a * b, () => checked(x * y));
        }

        Assert.Equal(Int256.MinValue, checked(S(-(BigInteger.One << 128)) * S(BigInteger.One << 127)));
        Assert.Throws<OverflowException>(() => checked(S(BigInteger.One << 128) * S(BigInteger.One << 127)));
    }

    [Fact]
    public void Division_truncates_toward_zero_and_the_remainder_takes_the_dividends_sign()
    {
        foreach ((BigInteger a, BigInteger b) in Pairs(43))
        {
            Int256 x = S(a), y = S(b);
            if (b.IsZero)
            {
                Assert.Throws<DivideByZeroException>(() => x / y);
                Assert.Throws<DivideByZeroException>(() => x % y);
                continue;
            }

            if (a == Min && b == -1)
            {
                continue;
            }

            Assert.Equal(BigInteger.Divide(a, b), Big(x / y));
            Assert.Equal(BigInteger.Remainder(a, b), Big(x % y));
            (Int256 q, Int256 r) = Int256.DivRem(x, y);
            Assert.Equal(BigInteger.Divide(a, b), Big(q));
            Assert.Equal(BigInteger.Remainder(a, b), Big(r));
        }
    }

    [Fact]
    public void Min_value_divided_by_minus_one_overflows_even_unchecked_as_int128_does()
    {
        Assert.Throws<OverflowException>(() => Int128.MinValue / Int128.NegativeOne);
        Assert.Throws<OverflowException>(() => Int128.MinValue % Int128.NegativeOne);
        Assert.Throws<OverflowException>(() => Int256.MinValue / Int256.NegativeOne);
        Assert.Throws<OverflowException>(() => Int256.MinValue % Int256.NegativeOne);
        Assert.Throws<OverflowException>(() => Int256.DivRem(Int256.MinValue, Int256.NegativeOne));
        Assert.Equal(Int256.MinValue, Int256.MinValue / Int256.One);
    }

    [Fact]
    public void Bitwise_shift_and_rotate_operators_match_big_integer()
    {
        var random = new Random(44);
        foreach ((BigInteger a, BigInteger b) in Pairs(45))
        {
            Int256 x = S(a), y = S(b);
            Assert.Equal(a & b, Big(x & y));
            Assert.Equal(a | b, Big(x | y));
            Assert.Equal(a ^ b, Big(x ^ y));
            Assert.Equal(-a - 1, Big(~x));

            int shift = random.Next(-300, 600);
            int s = shift & 255;
            BigInteger pattern = WideIntegerTestData.WrapUnsigned(a);
            Assert.Equal(WideIntegerTestData.WrapSigned(a << s), Big(x << shift));
            Assert.Equal(a >> s, Big(x >> shift));
            Assert.Equal(WideIntegerTestData.WrapSigned(pattern >> s), Big(x >>> shift));
            Assert.Equal(WideIntegerTestData.WrapSigned((pattern << s) | (pattern >> (256 - s))), Big(Int256.RotateLeft(x, shift)));
            Assert.Equal(WideIntegerTestData.WrapSigned((pattern >> s) | (pattern << (256 - s))), Big(Int256.RotateRight(x, shift)));
        }
    }

    [Fact]
    public void Comparison_and_bit_counts_match_big_integer()
    {
        foreach ((BigInteger a, BigInteger b) in Pairs(46))
        {
            Int256 x = S(a), y = S(b);
            Assert.Equal(a.CompareTo(b), x.CompareTo(y));
            Assert.Equal(a < b, x < y);
            Assert.Equal(a <= b, x <= y);
            Assert.Equal(a > b, x > y);
            Assert.Equal(a >= b, x >= y);
            Assert.Equal(a == b, x == y);
            Assert.Equal(a == b, x.Equals((object)y));

            BigInteger pattern = WideIntegerTestData.WrapUnsigned(a);
            Assert.Equal(256 - (long)pattern.GetBitLength(), Big(Int256.LeadingZeroCount(x)));
            Assert.Equal(a.IsZero ? 256 : (BigInteger)(long)BigInteger.TrailingZeroCount(a), Big(Int256.TrailingZeroCount(x)));
            Assert.Equal((BigInteger)(long)BigInteger.PopCount(pattern), Big(Int256.PopCount(x)));
            Assert.Equal(a.Sign > 0 && a.IsPowerOfTwo, Int256.IsPow2(x));
            Assert.Equal(a.Sign, Int256.Sign(x));
            Assert.Equal(a.Sign < 0, Int256.IsNegative(x));
            Assert.Equal(a.Sign >= 0, Int256.IsPositive(x));
            Assert.Equal(a.IsEven, Int256.IsEvenInteger(x));
            if (a.Sign >= 0)
            {
                Assert.Equal(a.IsZero ? 0 : (BigInteger)((long)a.GetBitLength() - 1), Big(Int256.Log2(x)));
            }
            else
            {
                Assert.Throws<ArgumentOutOfRangeException>(() => Int256.Log2(x));
            }
        }
    }

    [Fact]
    public void Operations_agree_with_int128_where_both_types_hold_the_values()
    {
        var random = new Random(47);
        Int128[] edges = [Int128.MinValue, Int128.MinValue + 1, -1, 0, 1, Int128.MaxValue - 1, Int128.MaxValue, long.MinValue, long.MaxValue];
        var values = edges.Concat(Enumerable.Range(0, WideIntegerTestData.Iterations).Select(_ => (Int128)(UInt128)(WideIntegerTestData.RandomUnsigned(random) & WideIntegerTestData.Mask128)))
            .ToList();
        for (int i = 0; i < values.Count; i++)
        {
            Int128 a = values[i];
            Int128 b = values[(i * 7 + 3) % values.Count];
            Int256 x = a, y = b;
            Assert.Equal(a.ToString(), x.ToString());
            Assert.Equal(a < b, x < y);
            if (b != 0 && !(a == Int128.MinValue && b == -1))
            {
                Assert.Equal((Int256)(a / b), x / y);
                Assert.Equal((Int256)(a % b), x % y);
            }

            Assert.Equal((Int256)(a >> (i & 127)), x >> (i & 127));
            Assert.Equal((Int256)Int128.MaxMagnitude(a, b), Int256.MaxMagnitude(x, y));
            Assert.Equal((Int256)Int128.MinMagnitude(a, b), Int256.MinMagnitude(x, y));
            if (a != Int128.MinValue)
            {
                // Int128's −MinValue wraps to MinValue; Int256 holds +2^127, so that one pair differs by design.
                Assert.Equal((Int256)Int128.MaxMagnitude(a, -a), Int256.MaxMagnitude(x, -x));
                Assert.Equal((Int256)Int128.MinMagnitude(a, -a), Int256.MinMagnitude(x, -x));
            }
            Assert.Equal(Int128.Sign(a), Int256.Sign(x));
            Assert.Equal((double)a, (double)x);
            Assert.Equal((float)a, (float)x);
            Assert.Equal((Half)a, (Half)x);
            Assert.Equal((int)a, (int)x);
            Assert.Equal((ulong)a, (ulong)x);
            Assert.Equal((UInt128)a, (UInt128)x);
            Assert.Equal(a, (Int128)x);
            Assert.Equal(a, checked((Int128)x));
            Assert.Equal(int.CreateSaturating(a), int.CreateSaturating(x));
            Assert.Equal(UInt128.CreateSaturating(a), UInt128.CreateSaturating(x));
            Assert.Equal(short.CreateTruncating(a), short.CreateTruncating(x));
        }
    }

    [Fact]
    public void Negation_absolute_value_and_copy_sign_overflow_only_at_min_value()
    {
        Assert.Equal(Int256.MinValue, -Int256.MinValue);
        Assert.Throws<OverflowException>(() => checked(-Int256.MinValue));
        Assert.Throws<OverflowException>(() => Int256.Abs(Int256.MinValue));
        Assert.Equal(Int256.MaxValue, Int256.Abs(-Int256.MaxValue));
        Assert.Equal((Int256)5, Int256.Abs(-5));
        Assert.Throws<OverflowException>(() => Int256.CopySign(Int256.MinValue, Int256.One));
        Assert.Equal(Int256.MinValue, Int256.CopySign(Int256.MinValue, Int256.NegativeOne));
        Assert.Equal((Int256)(-5), Int256.CopySign(5, -1));
        Assert.Equal((Int256)5, Int256.CopySign(-5, 0));
        Assert.Equal(Int256.MinValue, Int256.MaxMagnitude(Int256.MinValue, Int256.MaxValue));
        Assert.Equal(Int256.MaxValue, Int256.MinMagnitude(Int256.MinValue, Int256.MaxValue));
        Assert.Equal((Int256)3, Int256.MaxMagnitude(-3, 3));
        Assert.Equal((Int256)(-3), Int256.MinMagnitude(-3, 3));
        Assert.Equal((Int256)2, Int256.Clamp(1, 2, 3));
        Assert.Throws<ArgumentException>(() => Int256.Clamp(1, 3, 2));
        Assert.Equal(Int256.Zero, Int256.Log2(Int256.Zero));
    }

    [Fact]
    public void Increment_and_decrement_wrap_or_throw_when_checked()
    {
        Int256 max = Int256.MaxValue;
        Assert.Equal(Int256.MinValue, ++max);
        Int256 min = Int256.MinValue;
        Assert.Equal(Int256.MaxValue, --min);
        Assert.Throws<OverflowException>(() =>
        {
            Int256 v = Int256.MaxValue;
            return checked(++v);
        });
        Assert.Throws<OverflowException>(() =>
        {
            Int256 v = Int256.MinValue;
            return checked(--v);
        });
    }

    [Fact]
    public void Canonical_text_round_trips_through_utf16_and_utf8()
    {
        var random = new Random(48);
        Span<char> chars = stackalloc char[100];
        Span<byte> bytes = stackalloc byte[100];
        foreach (BigInteger a in WideIntegerTestData.EdgeSigned().Concat(Enumerable.Range(0, WideIntegerTestData.Iterations).Select(_ => WideIntegerTestData.RandomSigned(random))))
        {
            Int256 x = S(a);
            string expected = a.ToString();
            Assert.Equal(expected, x.ToString());
            Assert.True(x.TryFormat(chars, out int charsWritten));
            Assert.Equal(expected, new string(chars[..charsWritten]));
            Assert.True(x.TryFormat(bytes, out int bytesWritten));
            Assert.Equal(expected, Encoding.UTF8.GetString(bytes[..bytesWritten]));
            Assert.Equal(x, Int256.Parse(expected));
            Assert.Equal(x, Int256.Parse(Encoding.UTF8.GetBytes(expected)));
            Assert.True(Int256.TryParse(expected, out Int256 parsed));
            Assert.Equal(x, parsed);
        }
    }

    [Fact]
    public void Formatting_reports_a_short_destination_and_rejects_format_strings()
    {
        Int256 x = -12345;
        Span<char> small = stackalloc char[5];
        Assert.False(x.TryFormat(small, out int written));
        Assert.Equal(0, written);
        Span<byte> exact = stackalloc byte[6];
        Assert.True(x.TryFormat(exact, out written));
        Assert.Equal(6, written);
        Assert.Throws<FormatException>(() => x.ToString("N", null));
        Assert.Throws<FormatException>(() => x.TryFormat(new char[10], out _, "G"));
        Assert.Equal("-12345", x.ToString(null, System.Globalization.CultureInfo.GetCultureInfo("ar-SA")));
    }

    [Theory]
    [InlineData("")]
    [InlineData("-")]
    [InlineData("--1")]
    [InlineData(" -1")]
    [InlineData("-1 ")]
    [InlineData("+1")]
    [InlineData("-01")]
    [InlineData("01")]
    [InlineData("-0")]
    [InlineData("1.")]
    [InlineData("1e3")]
    [InlineData("−1")]
    public void Parsing_rejects_text_that_is_not_canonical(string text)
    {
        Assert.Throws<FormatException>(() => Int256.Parse(text));
        Assert.False(Int256.TryParse(text, out _));
        Assert.False(Int256.TryParse(Encoding.UTF8.GetBytes(text), out _));
    }

    [Theory]
    [InlineData("57896044618658097711785492504343953926634992332820282019728792003956564819968")]
    [InlineData("-57896044618658097711785492504343953926634992332820282019728792003956564819969")]
    [InlineData("115792089237316195423570985008687907853269984665640564039457584007913129639936")]
    [InlineData("-999999999999999999999999999999999999999999999999999999999999999999999999999999999")]
    public void Parsing_out_of_range_text_overflows(string text)
    {
        Assert.Throws<OverflowException>(() => Int256.Parse(text));
        Assert.False(Int256.TryParse(text, out _));
        Assert.Throws<OverflowException>(() => Int256.Parse(Encoding.UTF8.GetBytes(text)));
    }

    [Fact]
    public void Formatting_and_parsing_spans_do_not_allocate()
    {
        Int256 value = Int256.MinValue;
        char[] chars = new char[100];
        byte[] bytes = new byte[100];
        value.TryFormat(chars, out int charCount);
        value.TryFormat(bytes, out int byteCount);
        Assert.Equal(0, WideIntegerTestData.AllocatedBytes(() => value.TryFormat(chars.AsSpan(), out _)));
        Assert.Equal(0, WideIntegerTestData.AllocatedBytes(() => value.TryFormat(bytes.AsSpan(), out _)));
        Assert.Equal(0, WideIntegerTestData.AllocatedBytes(() => Int256.TryParse(chars.AsSpan(0, charCount), out _)));
        Assert.Equal(0, WideIntegerTestData.AllocatedBytes(() => Int256.TryParse(bytes.AsSpan(0, byteCount), out _)));
    }

    [Fact]
    public void Conversion_to_binary_floating_point_is_correctly_rounded()
    {
        var random = new Random(49);
        var values = WideIntegerTestData.EdgeSigned().Concat(Enumerable.Range(0, WideIntegerTestData.Iterations).Select(_ => WideIntegerTestData.RandomSigned(random))).ToList();
        foreach (int precision in new[] { 11, 24, 53 })
        {
            foreach (int top in new[] { precision + 1, 64, 130, 255 })
            {
                BigInteger @base = BigInteger.One << (top - 1);
                BigInteger half = BigInteger.One << (top - precision - 1);
                foreach (BigInteger v in new[] { @base + half, @base + (3 * half), @base + half + 1, @base + half - 1 })
                {
                    values.Add(v);
                    values.Add(-v);
                }
            }
        }

        foreach (BigInteger a in values.Where(InRange))
        {
            Int256 x = S(a);
            WideIntegerTestData.AssertNearestEven(a, (double)x);
            WideIntegerTestData.AssertNearestEven(a, (float)x);
            WideIntegerTestData.AssertNearestEven(a, (Half)x);
        }

        Assert.Equal(-Math.ScaleB(1.0, 255), (double)Int256.MinValue);
        Assert.Equal(Math.ScaleB(1.0, 255), (double)Int256.MaxValue);
        Assert.Equal(Half.NegativeInfinity, (Half)Int256.MinValue);
        Assert.Equal(0.0, (double)Int256.Zero);
        Assert.False(double.IsNegative((double)Int256.Zero));
    }

    [Fact]
    public void Conversion_from_binary_floating_point_truncates_and_saturates_like_int128()
    {
        var random = new Random(50);
        for (int i = 0; i < WideIntegerTestData.Iterations; i++)
        {
            double d = Math.ScaleB(random.NextDouble(), random.Next(-5, 260)) * (random.Next(2) == 0 ? 1 : -1);
            BigInteger exact = new BigInteger(Math.Truncate(d));
            if (InRange(exact))
            {
                Assert.Equal(exact, Big((Int256)d));
                Assert.Equal(exact, Big(checked((Int256)d)));
                Assert.Equal(exact, Big(Int256.CreateChecked(d)));
            }
            else
            {
                Assert.Equal(exact.Sign < 0 ? Int256.MinValue : Int256.MaxValue, (Int256)d);
                Assert.Equal(exact.Sign < 0 ? Int256.MinValue : Int256.MaxValue, Int256.CreateSaturating(d));
                Assert.Throws<OverflowException>(() => checked((Int256)d));
                Assert.Throws<OverflowException>(() => Int256.CreateChecked(d));
            }

            if (Math.Abs(d) < Math.ScaleB(1.0, 127))
            {
                Assert.Equal((Int256)(Int128)d, (Int256)d);
            }
        }

        foreach (double d in new[] { double.NaN, double.NegativeInfinity, double.PositiveInfinity, -1.0, -0.5, -0.0, 0.0, 0.99, -0.99 })
        {
            Int256 saturated = (Int256)d;
            Int128 reference = (Int128)d;
            Assert.Equal(Int128.IsNegative(reference), Int256.IsNegative(saturated));
            if (reference != Int128.MinValue && reference != Int128.MaxValue)
            {
                Assert.Equal((Int256)reference, saturated);
            }

            bool referenceThrows = Throws(() => _ = checked((Int128)d));
            Assert.Equal(referenceThrows, Throws(() => _ = checked((Int256)d)));
        }

        Assert.Equal(Int256.MinValue, (Int256)(-Math.ScaleB(1.0, 255)));
        Assert.Equal(Int256.MinValue, checked((Int256)(-Math.ScaleB(1.0, 255))));
        Assert.Throws<OverflowException>(() => checked((Int256)Math.ScaleB(1.0, 255)));
        Assert.Equal(Int256.Zero, (Int256)double.NaN);
        Assert.Equal((Int256)(-65504), (Int256)(-Half.MaxValue));
        Assert.Equal((Int256)(-65504), checked((Int256)(-Half.MaxValue)));
        Assert.Equal((Int256)(-3), (Int256)(-3.9f));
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
        Assert.Equal((Int256)(-12), (Int256)(-12.99m));
        Assert.Equal((Int256)(Int128)decimal.MinValue, (Int256)decimal.MinValue);
        Assert.Equal(decimal.MinValue, (decimal)(Int256)decimal.MinValue);
        Assert.Equal(-123456789012345678901234567m, (decimal)S(BigInteger.Parse("-123456789012345678901234567")));
        Assert.Throws<OverflowException>(() => (decimal)S(new BigInteger(decimal.MinValue) - 1));
        Assert.Equal(decimal.MinValue, decimal.CreateSaturating(Int256.MinValue));
        Assert.Equal(decimal.MaxValue, decimal.CreateTruncating(Int256.MaxValue));
        Assert.Throws<OverflowException>(() => decimal.CreateChecked(Int256.MinValue));
        Assert.Equal((Int256)(-1), Int256.CreateTruncating(-1.5m));
    }

    [Fact]
    public void Conversion_with_big_integer_is_exact_or_throws()
    {
        var random = new Random(51);
        for (int i = 0; i < WideIntegerTestData.Iterations; i++)
        {
            BigInteger a = WideIntegerTestData.RandomSigned(random);
            Assert.Equal(a, (BigInteger)S(a));
            Assert.Equal(S(a), (Int256)a);
            Assert.Equal(a, BigInteger.CreateChecked(S(a)));
        }

        Assert.Throws<OverflowException>(() => (Int256)WideIntegerTestData.TwoPow255);
        Assert.Throws<OverflowException>(() => (Int256)(Min - 1));
        Assert.Equal(Int256.MinValue, (Int256)Min);
        Assert.Equal(Int256.MinValue, Int256.CreateTruncating(WideIntegerTestData.TwoPow255));
        Assert.Equal(Int256.MaxValue, Int256.CreateSaturating(WideIntegerTestData.TwoPow256));
        Assert.Equal(Int256.MinValue, Int256.CreateSaturating(-WideIntegerTestData.TwoPow256));
    }

    [Fact]
    public void Conversion_with_primitive_integers_and_uint256_mirrors_int128()
    {
        Assert.Equal((Int256)(-1), (Int256)(sbyte)-1);
        Assert.Equal((Int256)255, (Int256)(byte)255);
        Assert.Equal(S(-(BigInteger)long.MaxValue - 1), (Int256)long.MinValue);
        Assert.Equal(S(ulong.MaxValue), (Int256)ulong.MaxValue);
        Assert.Equal(S((BigInteger)UInt128.MaxValue), (Int256)UInt128.MaxValue);
        Assert.Equal(S((BigInteger)Int128.MinValue), (Int256)Int128.MinValue);
        Assert.Throws<OverflowException>(() => checked((int)S((BigInteger)int.MaxValue + 1)));
        Assert.Throws<OverflowException>(() => checked((uint)(Int256)(-1)));
        Assert.Throws<OverflowException>(() => checked((Int128)S((BigInteger)Int128.MaxValue + 1)));
        Assert.Throws<OverflowException>(() => checked((UInt128)S(-1)));
        Assert.Throws<OverflowException>(() => checked((UInt128)S((BigInteger)UInt128.MaxValue + 1)));
        Assert.Equal(UInt128.MaxValue, checked((UInt128)S((BigInteger)UInt128.MaxValue)));
        Assert.Equal(Int128.MinValue, checked((Int128)S((BigInteger)Int128.MinValue)));
        Assert.Equal(int.MinValue, int.CreateSaturating(Int256.MinValue));
        Assert.Equal(0u, uint.CreateSaturating(Int256.MinValue));
        Assert.Equal(UInt128.MaxValue, UInt128.CreateSaturating(Int256.MaxValue));
        Assert.Throws<OverflowException>(() => long.CreateChecked(Int256.MinValue));
        Assert.Equal(-1L, long.CreateChecked((Int256)(-1)));
        Assert.Equal(0, int.CreateTruncating(Int256.MinValue));
        Assert.Equal(-1, int.CreateTruncating(Int256.MaxValue));

        Assert.Equal(UInt256.MaxValue, (UInt256)Int256.NegativeOne);
        Assert.Equal(Int256.NegativeOne, (Int256)UInt256.MaxValue);
        Assert.Throws<OverflowException>(() => checked((UInt256)Int256.NegativeOne));
        Assert.Throws<OverflowException>(() => checked((Int256)UInt256.MaxValue));
        Assert.Equal(UInt256.Zero, UInt256.CreateSaturating(Int256.MinValue));
        Assert.Equal(WideIntegerTestData.U(WideIntegerTestData.TwoPow255), UInt256.CreateTruncating(Int256.MinValue));
        Assert.Throws<OverflowException>(() => UInt256.CreateChecked(Int256.MinValue));
        Assert.Equal((UInt256)Int256.MaxValue, UInt256.CreateChecked(Int256.MaxValue));
    }

    [Fact]
    public void Generic_math_works_through_ibinaryinteger_and_isignednumber()
    {
        BigInteger factorial57 = 1;
        for (int i = 2; i <= 57; i++)
        {
            factorial57 *= i;
        }

        Assert.Equal(factorial57, Big(WideIntegerTestData.Factorial<Int256>(57)));
        Assert.Throws<OverflowException>(() => WideIntegerTestData.Factorial<Int256>(58));
        Int256[] values = [Int256.MinValue + 2, Int256.NegativeOne, Int256.NegativeOne];
        Assert.Equal(Int256.MinValue, WideIntegerTestData.CheckedSum<Int256>(values));
        values[2] = -2;
        Assert.Throws<OverflowException>(() => WideIntegerTestData.CheckedSum<Int256>(values));
        Assert.Equal(Int256.NegativeOne, NegativeOne<Int256>());
        Assert.Equal((Int256)(-7), Negate<Int256>(7));
    }

    private static T NegativeOne<T>()
        where T : ISignedNumber<T> => T.NegativeOne;

    private static T Negate<T>(T value)
        where T : INumber<T> => -value;

    [Fact]
    public void Writing_bytes_gives_the_twos_complement_pattern_and_the_shortest_bit_length()
    {
        var random = new Random(52);
        foreach (BigInteger a in WideIntegerTestData.EdgeSigned().Concat(Enumerable.Range(0, 500).Select(_ => WideIntegerTestData.RandomSigned(random))))
        {
            IBinaryInteger<Int256> x = S(a);
            byte[] little = new byte[32];
            byte[] big = new byte[32];
            Assert.Equal(32, x.WriteLittleEndian(little));
            Assert.Equal(32, x.WriteBigEndian(big));
            byte[] expected = new byte[32];
            WideIntegerTestData.WrapUnsigned(a).TryWriteBytes(expected, out _, isUnsigned: true, isBigEndian: false);
            Assert.Equal(expected, little);
            Assert.Equal(expected.Reverse().ToArray(), big);

            // Int128's rule: a non-negative value needs its bit length; a negative one its complement's, plus the sign bit.
            long shortest = a.Sign >= 0 ? (long)a.GetBitLength() : (long)(-a - 1).GetBitLength() + 1;
            Assert.Equal(shortest, x.GetShortestBitLength());
        }

        Assert.Equal(((IBinaryInteger<Int128>)(Int128)(-1)).GetShortestBitLength(), ((IBinaryInteger<Int256>)Int256.NegativeOne).GetShortestBitLength());
        Assert.Equal(((IBinaryInteger<Int128>)(Int128)(-128)).GetShortestBitLength(), ((IBinaryInteger<Int256>)(Int256)(-128)).GetShortestBitLength());
    }

    [Fact]
    public void Reading_bytes_accepts_exactly_the_values_in_range_as_int128_does()
    {
        var random = new Random(53);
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
            bool fits = InRange(big);
            Assert.Equal(fits, WideIntegerTestData.TryReadBigEndian(bytes, isUnsigned, out Int256 fromBig));
            if (fits)
            {
                Assert.Equal(big, Big(fromBig));
            }

            Assert.Equal(fits, WideIntegerTestData.TryReadLittleEndian(bytes.Reverse().ToArray(), isUnsigned, out Int256 fromLittle));
            if (fits)
            {
                Assert.Equal(big, Big(fromLittle));
            }

            // The same rule on Int128, so the semantics match the BCL's.
            byte[] narrow = bytes.Length > 20 ? bytes[..20] : bytes;
            BigInteger narrowBig = narrow.Length == 0 ? 0 : new BigInteger(narrow, isUnsigned, isBigEndian: true);
            bool narrowFits = narrowBig >= (BigInteger)Int128.MinValue && narrowBig <= (BigInteger)Int128.MaxValue;
            Assert.Equal(narrowFits, WideIntegerTestData.TryReadBigEndian(narrow, isUnsigned, out Int128 narrowValue));
            if (narrowFits)
            {
                Assert.Equal(narrowBig, (BigInteger)narrowValue);
            }
        }
    }
}
