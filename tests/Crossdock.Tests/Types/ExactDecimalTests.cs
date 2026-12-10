using System.Globalization;
using System.Numerics;
using Crossdock.Infrastructure.Types;

namespace Crossdock.Tests.Types;

public class ExactDecimalTests
{
    private static readonly BigInteger Max = BigInteger.Pow(10, 38) - 1;

    private static ExactDecimal D(string text) => ExactDecimal.Parse(text);

    private static string Text(decimal value) => value.ToString(CultureInfo.InvariantCulture);

    [Fact]
    public void A_value_keeps_its_coefficient_and_scale()
    {
        var value = new ExactDecimal(1250, 2);

        Assert.Equal((Int128)1250, value.Coefficient);
        Assert.Equal(2, value.Scale);
        Assert.Equal("12.50", value.ToString());
    }

    [Fact]
    public void The_constructor_rejects_a_coefficient_of_39_digits_and_a_scale_outside_0_to_38()
    {
        Int128 tenTo38 = (Int128)BigInteger.Pow(10, 38);

        Assert.Throws<ArgumentOutOfRangeException>(() => new ExactDecimal(tenTo38, 0));
        Assert.Throws<ArgumentOutOfRangeException>(() => new ExactDecimal(-tenTo38, 0));
        Assert.Throws<ArgumentOutOfRangeException>(() => new ExactDecimal(1, 39));
        Assert.Throws<ArgumentOutOfRangeException>(() => new ExactDecimal(1, -1));
        Assert.Equal("99999999999999999999999999999999999999", new ExactDecimal(tenTo38 - 1, 0).ToString());
        Assert.Equal("-0.99999999999999999999999999999999999999", new ExactDecimal(-(tenTo38 - 1), 38).ToString());
    }

    [Fact]
    public void Equality_and_order_are_numeric_while_the_scale_is_kept()
    {
        Assert.Equal(D("1.0"), D("1.00"));
        Assert.True(D("1.0") == D("1"));
        Assert.Equal(D("1.0").GetHashCode(), D("1.000").GetHashCode());
        Assert.Equal(D("0").GetHashCode(), D("0.000").GetHashCode());
        Assert.Equal(D("-120").GetHashCode(), D("-120.0000").GetHashCode());
        Assert.True(D("1.01") > D("1.0099999"));
        Assert.True(D("-1.01") < D("-1.0099999"));
        Assert.Equal(0, D("2.50").CompareTo(D("2.5")));
        Assert.Equal("1.00", D("1.00").ToString());
        Assert.True(D("99999999999999999999999999999999999999") > D("0.99999999999999999999999999999999999999"));
        Assert.True(D("-99999999999999999999999999999999999999") < D("-0.99999999999999999999999999999999999999"));
        Assert.Equal(1, D("1").CompareTo((object?)null));
        Assert.Throws<ArgumentException>(() => D("1").CompareTo("1"));
        Assert.False(D("1").Equals("1"));
    }

    [Fact]
    public void Numeric_comparison_and_hashing_agree_with_decimal_on_random_values()
    {
        var random = new Random(23_001);
        for (int i = 0; i < 20_000; i++)
        {
            decimal a = RandomDecimal(random, 15);
            decimal b = random.Next(4) == 0 ? a * (decimal)Math.Pow(10, random.Next(0, 3)) / (decimal)Math.Pow(10, random.Next(0, 3)) : RandomDecimal(random, 15);
            var x = (ExactDecimal)a;
            var y = (ExactDecimal)b;

            Assert.Equal(Math.Sign(a.CompareTo(b)), Math.Sign(x.CompareTo(y)));
            Assert.Equal(a == b, x == y);
            if (a == b)
            {
                Assert.Equal(x.GetHashCode(), y.GetHashCode());
            }
        }
    }

    public static TheoryData<string, int, MidpointRounding, string> RoundingTable() => new()
    {
        { "2.5", 0, MidpointRounding.ToEven, "2" },
        { "2.5", 0, MidpointRounding.AwayFromZero, "3" },
        { "2.5", 0, MidpointRounding.ToZero, "2" },
        { "2.5", 0, MidpointRounding.ToNegativeInfinity, "2" },
        { "2.5", 0, MidpointRounding.ToPositiveInfinity, "3" },
        { "-2.5", 0, MidpointRounding.ToEven, "-2" },
        { "-2.5", 0, MidpointRounding.AwayFromZero, "-3" },
        { "-2.5", 0, MidpointRounding.ToZero, "-2" },
        { "-2.5", 0, MidpointRounding.ToNegativeInfinity, "-3" },
        { "-2.5", 0, MidpointRounding.ToPositiveInfinity, "-2" },
        { "1.5", 0, MidpointRounding.ToEven, "2" },
        { "1.5", 0, MidpointRounding.AwayFromZero, "2" },
        { "1.5", 0, MidpointRounding.ToZero, "1" },
        { "1.5", 0, MidpointRounding.ToNegativeInfinity, "1" },
        { "1.5", 0, MidpointRounding.ToPositiveInfinity, "2" },
        { "0.5", 0, MidpointRounding.ToEven, "0" },
        { "0.5", 0, MidpointRounding.AwayFromZero, "1" },
        { "0.5", 0, MidpointRounding.ToZero, "0" },
        { "0.5", 0, MidpointRounding.ToNegativeInfinity, "0" },
        { "0.5", 0, MidpointRounding.ToPositiveInfinity, "1" },
        { "-0.5", 0, MidpointRounding.ToEven, "0" },
        { "-0.5", 0, MidpointRounding.AwayFromZero, "-1" },
        { "-0.5", 0, MidpointRounding.ToZero, "0" },
        { "-0.5", 0, MidpointRounding.ToNegativeInfinity, "-1" },
        { "-0.5", 0, MidpointRounding.ToPositiveInfinity, "0" },
        { "2.51", 0, MidpointRounding.ToEven, "3" },
        { "2.51", 0, MidpointRounding.AwayFromZero, "3" },
        { "2.51", 0, MidpointRounding.ToZero, "2" },
        { "2.51", 0, MidpointRounding.ToNegativeInfinity, "2" },
        { "2.51", 0, MidpointRounding.ToPositiveInfinity, "3" },
        { "2.49", 0, MidpointRounding.ToEven, "2" },
        { "2.49", 0, MidpointRounding.AwayFromZero, "2" },
        { "2.49", 0, MidpointRounding.ToZero, "2" },
        { "2.49", 0, MidpointRounding.ToNegativeInfinity, "2" },
        { "2.49", 0, MidpointRounding.ToPositiveInfinity, "3" },
        { "-2.51", 0, MidpointRounding.ToEven, "-3" },
        { "-2.51", 0, MidpointRounding.AwayFromZero, "-3" },
        { "-2.51", 0, MidpointRounding.ToZero, "-2" },
        { "-2.51", 0, MidpointRounding.ToNegativeInfinity, "-3" },
        { "-2.51", 0, MidpointRounding.ToPositiveInfinity, "-2" },
        { "-2.49", 0, MidpointRounding.ToEven, "-2" },
        { "-2.49", 0, MidpointRounding.ToNegativeInfinity, "-3" },
        { "-2.49", 0, MidpointRounding.ToPositiveInfinity, "-2" },
        { "1.2345", 2, MidpointRounding.ToEven, "1.23" },
        { "1.2350", 2, MidpointRounding.ToEven, "1.24" },
        { "1.2450", 2, MidpointRounding.ToEven, "1.24" },
        { "1.2450", 2, MidpointRounding.AwayFromZero, "1.25" },
        { "-1.2450", 2, MidpointRounding.ToNegativeInfinity, "-1.25" },
        { "0.00", 1, MidpointRounding.ToPositiveInfinity, "0.0" },
        { "-0.01", 1, MidpointRounding.ToPositiveInfinity, "0.0" },
        { "-0.01", 1, MidpointRounding.ToNegativeInfinity, "-0.1" },
        { "9.99", 1, MidpointRounding.ToEven, "10.0" },
    };

    [Theory]
    [MemberData(nameof(RoundingTable))]
    public void Rescale_rounds_under_each_of_the_five_modes(string value, int scale, MidpointRounding mode, string expected)
    {
        ExactDecimal rounded = D(value).Rescale(scale, mode);

        Assert.Equal(expected, rounded.ToString());
        Assert.Equal(decimal.Round(decimal.Parse(value, CultureInfo.InvariantCulture), scale, mode), (decimal)rounded);
    }

    [Fact]
    public void Round_matches_decimal_Round_on_random_values_in_every_mode()
    {
        var random = new Random(23_002);
        MidpointRounding[] modes = Enum.GetValues<MidpointRounding>();
        for (int i = 0; i < 40_000; i++)
        {
            decimal value = RandomDecimal(random, 27);
            int digits = random.Next(0, 12);
            MidpointRounding mode = modes[random.Next(modes.Length)];
            decimal expected = decimal.Round(value, digits, mode);

            ExactDecimal actual = ExactDecimal.Round((ExactDecimal)value, digits, mode);

            Assert.Equal(Text(expected), actual.ToString());
        }
    }

    [Fact]
    public void Truncate_floor_ceiling_and_round_give_integers_at_scale_0()
    {
        Assert.Equal("-2", ExactDecimal.Truncate(D("-2.7")).ToString());
        Assert.Equal("-3", ExactDecimal.Floor(D("-2.1")).ToString());
        Assert.Equal("2", ExactDecimal.Floor(D("2.9")).ToString());
        Assert.Equal("3", ExactDecimal.Ceiling(D("2.1")).ToString());
        Assert.Equal("-2", ExactDecimal.Ceiling(D("-2.9")).ToString());
        Assert.Equal("2", ExactDecimal.Round(D("2.5")).ToString());
        Assert.Equal("4", ExactDecimal.Round(D("3.5")).ToString());
        Assert.Equal("1", ExactDecimal.Truncate(D("1.00")).ToString());
        Assert.Equal("2.5", ExactDecimal.Round(D("2.5"), 3).ToString());
        Assert.Equal("2.52", ExactDecimal.Round(D("2.515"), 2).ToString());
    }

    [Fact]
    public void Rescale_up_is_exact_and_overflows_past_38_digits()
    {
        Assert.Equal("1.2000", D("1.2").Rescale(4, MidpointRounding.ToZero).ToString());
        Assert.Equal("0." + new string('0', 38), D("0").Rescale(38, MidpointRounding.ToEven).ToString());
        Assert.Throws<OverflowException>(() => D("10").Rescale(37, MidpointRounding.ToEven));
        Assert.Equal(37, D("9").Rescale(37, MidpointRounding.ToEven).Scale);
        Assert.Throws<ArgumentOutOfRangeException>(() => D("1").Rescale(39, MidpointRounding.ToEven));
        Assert.Throws<ArgumentException>(() => D("1").Rescale(0, (MidpointRounding)5));
    }

    [Fact]
    public void Rounding_up_at_38_digits_overflows_only_when_the_result_needs_39()
    {
        var nines = D(new string('9', 38));

        Assert.Equal(nines, nines.Rescale(0, MidpointRounding.AwayFromZero));
        Assert.Equal("10000000000000000000000000000000000000", D(new string('9', 37) + ".9").Rescale(0, MidpointRounding.AwayFromZero).ToString());
    }

    [Fact]
    public void Addition_and_subtraction_are_exact_at_the_larger_scale()
    {
        Assert.Equal("3.75", (D("1.25") + D("2.5")).ToString());
        Assert.Equal("-1.25", (D("1.25") - D("2.5")).ToString());
        Assert.Equal("0.00", (D("1.25") - D("1.25")).ToString());
        Assert.Equal("1.10", (D("1") + D("0.10")).ToString());
    }

    [Fact]
    public void Addition_overflows_at_38_digits_and_not_before()
    {
        var max = ExactDecimal.MaxValue;

        Assert.Throws<OverflowException>(() => max + ExactDecimal.One);
        Assert.Throws<OverflowException>(() => ExactDecimal.MinValue - ExactDecimal.One);
        Assert.Throws<OverflowException>(() => checked(max + ExactDecimal.One));
        Assert.Equal(max, (max - ExactDecimal.One) + ExactDecimal.One);
        Assert.Throws<OverflowException>(() => D("0." + new string('9', 38)) + D("1"));

        // An operand that overflows when aligned can still give a sum that fits.
        ExactDecimal sum = D("1" + new string('0', 36)) - D("0.1");
        Assert.Equal(new string('9', 36) + ".9", sum.ToString());
    }

    [Fact]
    public void Addition_subtraction_and_multiplication_agree_with_decimal_on_random_values()
    {
        var random = new Random(23_003);
        for (int i = 0; i < 40_000; i++)
        {
            decimal a = RandomDecimal(random, 13);
            decimal b = RandomDecimal(random, 13);
            var x = (ExactDecimal)a;
            var y = (ExactDecimal)b;

            AssertSame(a + b, x + y, $"{a} + {b}");
            AssertSame(a - b, x - y, $"{a} - {b}");
            if (a == 0 || b == 0)
            {
                // decimal's * gives scale 0 for a zero operand; ExactDecimal keeps the sum of the scales.
                Assert.Equal(x.Scale + y.Scale, (x * y).Scale);
                Assert.True(ExactDecimal.IsZero(x * y));
            }
            else
            {
                AssertSame(a * b, x * y, $"{a} * {b}");
            }
            if (b != 0)
            {
                // decimal's % keeps the dividend's scale for a zero dividend; ExactDecimal always uses the larger scale.
                ExactDecimal r = x % y;
                Assert.Equal(a % b, (decimal)r);
                Assert.Equal(Math.Max(x.Scale, y.Scale), r.Scale);
            }
        }
    }

    [Fact]
    public void Arithmetic_agrees_with_BigInteger_near_the_38_digit_limit()
    {
        var random = new Random(23_004);
        for (int i = 0; i < 20_000; i++)
        {
            (BigInteger ca, int sa) = RandomWide(random);
            (BigInteger cb, int sb) = RandomWide(random);
            var x = new ExactDecimal((Int128)ca, sa);
            var y = new ExactDecimal((Int128)cb, sb);

            int s = Math.Max(sa, sb);
            BigInteger sum = (ca * BigInteger.Pow(10, s - sa)) + (cb * BigInteger.Pow(10, s - sb));
            if (BigInteger.Abs(sum) <= Max)
            {
                ExactDecimal z = x + y;
                Assert.Equal(sum, (BigInteger)z.Coefficient);
                Assert.Equal(s, z.Scale);
            }
            else
            {
                Assert.Throws<OverflowException>(() => x + y);
            }

            BigInteger product = ca * cb;
            int ps = sa + sb;
            while ((ps > 38 || BigInteger.Abs(product) > Max) && ps > 0 && (product % 10).IsZero)
            {
                product /= 10;
                ps--;
            }

            if (ps <= 38 && BigInteger.Abs(product) <= Max)
            {
                ExactDecimal z = x * y;
                Assert.Equal(product, (BigInteger)z.Coefficient);
                Assert.Equal(ps, z.Scale);
            }
            else
            {
                Assert.Throws<OverflowException>(() => x * y);
            }
        }
    }

    [Fact]
    public void Multiplication_drops_trailing_zeros_only_as_far_as_needed()
    {
        // 20 + 20 fraction digits would be scale 40: two trailing zeros are dropped, giving scale 38.
        ExactDecimal a = D("0.10000000000000000000");
        ExactDecimal b = D("0.00000000000000000010");
        ExactDecimal product = a * b;

        Assert.Equal(38, product.Scale);
        Assert.Equal("0.00000000000000000001000000000000000000", product.ToString());
        Assert.Equal("1.0000", (D("1.00") * D("1.00")).ToString());
        Assert.Throws<OverflowException>(() => D("0.00000000000000000001") * D("0.0000000000000000001"));
        Assert.Throws<OverflowException>(() => D(new string('9', 20)) * D(new string('9', 19)));
        Assert.Equal("0.00", (D("0.0000000000000000000000000000000000000") * D("0.000")).Rescale(2, MidpointRounding.ToEven).ToString());
        Assert.Equal(38, (D("0.00000000000000000000") * D("0.000000000000000000000")).Scale);
    }

    [Fact]
    public void The_division_operator_is_exact_or_throws()
    {
        Assert.Equal("0.125", (D("1") / D("8")).ToString());
        Assert.Equal("0.5", (D("1.00") / D("2")).ToString());
        Assert.Equal("4", (D("10") / D("2.5")).ToString());
        Assert.Equal("-0.04", (D("0.1") / D("-2.5")).ToString());
        Assert.Equal("0", (D("0.00") / D("3")).ToString());
        Assert.Throws<ArithmeticException>(() => D("1") / D("3"));
        Assert.Throws<DivideByZeroException>(() => D("1") / D("0.00"));
        Assert.Throws<OverflowException>(() => D(new string('9', 38)) / D("0.1"));

        // 1 / 2^39 needs 39 fraction digits.
        ExactDecimal twoTo39 = (ExactDecimal)549755813888m;
        Assert.Throws<ArithmeticException>(() => D("1") / twoTo39);
        Assert.Equal(38, (D("1") / (twoTo39 / D("2"))).Scale);
    }

    [Fact]
    public void Divide_rounds_to_the_requested_scale_in_each_mode()
    {
        Assert.Equal("0.33", ExactDecimal.Divide(D("1"), D("3"), 2, MidpointRounding.ToEven).ToString());
        Assert.Equal("0.67", ExactDecimal.Divide(D("2"), D("3"), 2, MidpointRounding.ToEven).ToString());
        Assert.Equal("0.66", ExactDecimal.Divide(D("2"), D("3"), 2, MidpointRounding.ToZero).ToString());
        Assert.Equal("-0.67", ExactDecimal.Divide(D("2"), D("-3"), 2, MidpointRounding.ToNegativeInfinity).ToString());
        Assert.Equal("-0.66", ExactDecimal.Divide(D("2"), D("-3"), 2, MidpointRounding.ToPositiveInfinity).ToString());
        Assert.Equal("0.12", ExactDecimal.Divide(D("1"), D("8"), 2, MidpointRounding.ToEven).ToString());
        Assert.Equal("0.13", ExactDecimal.Divide(D("1"), D("8"), 2, MidpointRounding.AwayFromZero).ToString());
        Assert.Equal("0.500", ExactDecimal.Divide(D("1"), D("2"), 3, MidpointRounding.ToEven).ToString());
        Assert.Throws<DivideByZeroException>(() => ExactDecimal.Divide(D("1"), D("0"), 2, MidpointRounding.ToEven));
        Assert.Equal(37, (ExactDecimal.Divide(D("1"), D("3"), 38, MidpointRounding.ToEven) * D("10")).Scale);
        Assert.Throws<OverflowException>(() => ExactDecimal.Divide(D("1"), D("3"), 38, MidpointRounding.ToEven) * D("10.1"));
        Assert.Throws<OverflowException>(() => ExactDecimal.Divide(D("10"), D("3"), 38, MidpointRounding.ToEven));
    }

    [Fact]
    public void Divide_agrees_with_a_floor_based_reference_on_random_values()
    {
        var random = new Random(23_005);
        MidpointRounding[] modes = Enum.GetValues<MidpointRounding>();
        for (int i = 0; i < 30_000; i++)
        {
            (BigInteger ca, int sa) = RandomWide(random);
            (BigInteger cb, int sb) = RandomWide(random);
            if (cb.IsZero)
            {
                continue;
            }

            int scale = random.Next(0, 39);
            MidpointRounding mode = modes[random.Next(modes.Length)];

            // The quotient at `scale` is N / D with D > 0; floor it, then pick per mode.
            BigInteger n = ca * BigInteger.Pow(10, sb + scale);
            BigInteger d = cb * BigInteger.Pow(10, sa);
            if (d.Sign < 0)
            {
                n = -n;
                d = -d;
            }

            BigInteger floor = BigInteger.Divide(n - (n.Sign < 0 ? d - 1 : 0), d);
            BigInteger excess = n - (floor * d); // 0 ≤ excess < d
            BigInteger expected = floor;
            if (!excess.IsZero)
            {
                int vsHalf = (excess * 2).CompareTo(d);
                bool up = mode switch
                {
                    MidpointRounding.ToNegativeInfinity => false,
                    MidpointRounding.ToPositiveInfinity => true,
                    MidpointRounding.ToZero => n.Sign < 0,
                    MidpointRounding.AwayFromZero => vsHalf > 0 || (vsHalf == 0 && n.Sign > 0),
                    _ => vsHalf > 0 || (vsHalf == 0 && !floor.IsEven),
                };
                expected = up ? floor + 1 : floor;
            }

            ExactDecimal x = new((Int128)ca, sa);
            ExactDecimal y = new((Int128)cb, sb);
            if (BigInteger.Abs(expected) <= Max)
            {
                ExactDecimal q = ExactDecimal.Divide(x, y, scale, mode);
                Assert.Equal(expected, (BigInteger)q.Coefficient);
                Assert.Equal(scale, q.Scale);
            }
            else
            {
                Assert.Throws<OverflowException>(() => ExactDecimal.Divide(x, y, scale, mode));
            }
        }
    }

    [Fact]
    public void Remainder_is_exact_truncated_and_takes_the_dividends_sign()
    {
        Assert.Equal("1.5", (D("7.5") % D("2")).ToString());
        Assert.Equal("-1.5", (D("-7.5") % D("2")).ToString());
        Assert.Equal("1.5", (D("7.5") % D("-2")).ToString());
        Assert.Equal("0.00", (D("6") % D("1.50")).ToString());
        Assert.Throws<DivideByZeroException>(() => D("1") % D("0.0"));
        Assert.Equal("0.0", (ExactDecimal.MaxValue % D("0.9")).ToString());
        Assert.Equal("0." + new string('0', 37) + "1", (D("1") % D("0." + new string('9', 38))).ToString());
    }

    [Fact]
    public void Negation_increment_and_decrement_keep_the_scale()
    {
        Assert.Equal("-12.50", (-D("12.50")).ToString());
        Assert.Equal("0.00", (-D("0.00")).ToString());
        Assert.Equal("12.50", (+D("12.50")).ToString());

        ExactDecimal value = D("1.25");
        value++;
        Assert.Equal("2.25", value.ToString());
        value--;
        value--;
        Assert.Equal("0.25", value.ToString());

        ExactDecimal max = ExactDecimal.MaxValue;
        Assert.Throws<OverflowException>(() => ++max);
        ExactDecimal deep = D("0." + new string('1', 38));
        Assert.Throws<OverflowException>(() => ++deep);
    }

    [Fact]
    public void Normalize_drops_trailing_fraction_zeros()
    {
        Assert.Equal("12.5", D("12.50").Normalize().ToString());
        Assert.Equal("0", D("0.000").Normalize().ToString());
        Assert.Equal("100", D("100").Normalize().ToString());
        Assert.Equal("-1", D("-1.000").Normalize().ToString());
    }

    [Fact]
    public void The_number_predicates_describe_the_value()
    {
        Assert.True(ExactDecimal.IsInteger(D("2.00")));
        Assert.False(ExactDecimal.IsInteger(D("2.01")));
        Assert.True(ExactDecimal.IsEvenInteger(D("-4.0")));
        Assert.True(ExactDecimal.IsOddInteger(D("3.000")));
        Assert.False(ExactDecimal.IsOddInteger(D("3.5")));
        Assert.True(ExactDecimal.IsZero(D("0.000")));
        Assert.True(ExactDecimal.IsPositive(D("0")));
        Assert.False(ExactDecimal.IsNegative(D("0")));
        Assert.True(ExactDecimal.IsNegative(D("-0.01")));
        Assert.False(ExactDecimal.IsNormal(D("0.0")));
        Assert.True(ExactDecimal.IsNormal(D("0.1")));
        Assert.True(ExactDecimal.IsCanonical(D("1.10")));
        Assert.True(ExactDecimal.IsFinite(D("1")));
        Assert.False(ExactDecimal.IsNaN(D("1")));
        Assert.Equal(-1, ExactDecimal.Sign(D("-0.5")));
        Assert.Equal(0, ExactDecimal.Sign(D("0.0")));
        Assert.Equal(10, ExactDecimal.Radix);
        Assert.Equal("1.5", ExactDecimal.Abs(D("-1.5")).ToString());
        Assert.Equal("-1.5", ExactDecimal.CopySign(D("1.5"), D("-3")).ToString());
        Assert.Equal("1.5", ExactDecimal.CopySign(D("-1.5"), D("0")).ToString());
    }

    [Fact]
    public void Max_min_and_magnitude_choices_break_ties_as_documented()
    {
        Assert.Equal("1.0", ExactDecimal.Max(D("1.0"), D("1.00")).ToString());
        Assert.Equal("1.00", ExactDecimal.Min(D("1.00"), D("1.0")).ToString());
        Assert.Equal("2", ExactDecimal.MaxMagnitude(D("-2"), D("2")).ToString());
        Assert.Equal("-2", ExactDecimal.MinMagnitude(D("2"), D("-2")).ToString());
        Assert.Equal("-3", ExactDecimal.MaxMagnitude(D("-3"), D("2")).ToString());
        Assert.Equal("2", ExactDecimal.MinMagnitude(D("-3"), D("2")).ToString());
        Assert.Equal("5.0", ExactDecimal.Clamp(D("5.0"), D("1"), D("5")).ToString());
        Assert.Equal("1", ExactDecimal.Clamp(D("0.5"), D("1"), D("5")).ToString());
        Assert.Throws<ArgumentException>(() => ExactDecimal.Clamp(D("1"), D("2"), D("1")));
    }

    [Fact]
    public void Generic_math_code_works_with_ExactDecimal()
    {
        ExactDecimal[] values = [D("1.25"), D("2.50"), D("-0.75")];

        Assert.Equal("3.00", Sum(values).ToString());
        Assert.Equal(D("3"), Sum(values));
        Assert.Equal("7", TimesThreePlusOne(D("2")).ToString());
        Assert.Equal("2.50", Largest(values).ToString());
        Assert.Equal(D("0.75"), AbsoluteDifference(D("1.25"), D("0.50")));
        Assert.Equal(1.5, double.CreateChecked(D("1.5")));
        Assert.Equal(-2, int.CreateChecked(D("-2.9")));
        Assert.True(IsOne(D("1.000")));
        Assert.Equal(ExactDecimal.NegativeOne, Negate(ExactDecimal.One));
    }

    private static T Sum<T>(IEnumerable<T> values)
        where T : INumber<T>
    {
        T total = T.Zero;
        foreach (T value in values)
        {
            total += value;
        }

        return total;
    }

    private static T TimesThreePlusOne<T>(T value)
        where T : INumber<T> => (value * T.CreateChecked(3)) + T.One;

    private static T Largest<T>(IEnumerable<T> values)
        where T : INumber<T> => values.Aggregate(T.Max);

    private static T AbsoluteDifference<T>(T a, T b)
        where T : INumber<T> => T.Abs(a - b);

    private static bool IsOne<T>(T value)
        where T : INumber<T> => value == T.MultiplicativeIdentity;

    private static T Negate<T>(T value)
        where T : ISignedNumber<T> => value * T.NegativeOne;

    private static void AssertSame(decimal expected, ExactDecimal actual, string what)
    {
        Assert.True(expected == (decimal)actual && expected.Scale == actual.Scale, $"{what}: decimal {Text(expected)}, ExactDecimal {actual}");
    }

    // A decimal with up to `digits` (at most 28) significant digits, a random sign and a scale of 0 to 12.
    internal static decimal RandomDecimal(Random random, int digits)
    {
        int n = random.Next(1, digits + 1);
        decimal coefficient = 0;
        for (int i = 0; i < n; i++)
        {
            coefficient = (coefficient * 10) + random.Next(10);
        }

        int[] bits = decimal.GetBits(coefficient);
        return new decimal(bits[0], bits[1], bits[2], random.Next(2) == 0, (byte)random.Next(0, 13));
    }

    // A coefficient of 1 to 38 digits (sometimes with trailing zeros) and a scale of 0 to 38.
    private static (BigInteger Coefficient, int Scale) RandomWide(Random random)
    {
        int digits = random.Next(1, 39);
        BigInteger c = 0;
        for (int i = 0; i < digits; i++)
        {
            c = (c * 10) + random.Next(10);
        }

        if (random.Next(3) == 0)
        {
            int zeros = random.Next(0, 38 - digits + 1);
            c *= BigInteger.Pow(10, zeros);
        }

        if (random.Next(2) == 0)
        {
            c = -c;
        }

        return (c, random.Next(0, 39));
    }
}
