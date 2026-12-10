using System.Globalization;
using System.Numerics;
using Crossdock.Infrastructure.Types;

namespace Crossdock.Tests.Types;

public class ExactDecimalConversionTests
{
    private static ExactDecimal D(string text) => ExactDecimal.Parse(text);

    [Fact]
    public void Conversion_from_decimal_is_exact_and_keeps_the_scale()
    {
        Assert.Equal("12.50", ((ExactDecimal)12.50m).ToString());
        Assert.Equal("-79228162514264337593543950335", ((ExactDecimal)decimal.MinValue).ToString());
        Assert.Equal("0.0000000000000000000000000001", ((ExactDecimal)0.0000000000000000000000000001m).ToString());
        Assert.Equal("0.00", ((ExactDecimal)(-0.00m)).ToString());
    }

    [Fact]
    public void Conversion_to_decimal_is_exact_or_throws()
    {
        Assert.Equal(12.50m, (decimal)D("12.50"));
        Assert.Equal(2, ((decimal)D("12.50")).Scale);
        Assert.Equal(decimal.MaxValue, (decimal)D("79228162514264337593543950335"));
        Assert.Throws<OverflowException>(() => (decimal)D("79228162514264337593543950336"));
        Assert.Throws<OverflowException>(() => (decimal)D("0.00000000000000000000000000001"));

        // Trailing zeros are dropped only as far as needed to fit.
        decimal one = (decimal)D("1." + new string('0', 37));
        Assert.Equal(1m, one);
        Assert.Equal(28, one.Scale);
        Assert.Equal(7.9228162514264337593543950335m, (decimal)D("7.9228162514264337593543950335000000000"));
    }

    [Fact]
    public void Every_random_decimal_round_trips()
    {
        var random = new Random(23_201);
        for (int i = 0; i < 20_000; i++)
        {
            decimal value = ExactDecimalTests.RandomDecimal(random, 28);
            decimal back = (decimal)(ExactDecimal)value;

            Assert.Equal(value, back);
            Assert.Equal(value.Scale, back.Scale);
        }
    }

    [Fact]
    public void Generic_conversion_from_integers_is_exact_and_range_checked()
    {
        Assert.Equal("42", ExactDecimal.CreateChecked(42).ToString());
        Assert.Equal("-128", ExactDecimal.CreateChecked(sbyte.MinValue).ToString());
        Assert.Equal("18446744073709551615", ExactDecimal.CreateChecked(ulong.MaxValue).ToString());
        Assert.Equal(new string('9', 38), ExactDecimal.CreateChecked((Int128)BigInteger.Pow(10, 38) - 1).ToString());
        Assert.Throws<OverflowException>(() => ExactDecimal.CreateChecked((Int128)BigInteger.Pow(10, 38)));
        Assert.Throws<OverflowException>(() => ExactDecimal.CreateChecked(UInt128.MaxValue));
        Assert.Throws<OverflowException>(() => ExactDecimal.CreateChecked(BigInteger.Pow(10, 40)));
        Assert.Equal(ExactDecimal.MaxValue, ExactDecimal.CreateSaturating(UInt128.MaxValue));
        Assert.Equal(ExactDecimal.MinValue, ExactDecimal.CreateSaturating(Int128.MinValue));
        Assert.Equal(ExactDecimal.MaxValue, ExactDecimal.CreateTruncating(BigInteger.Pow(10, 40)));
        Assert.Equal("12.5", ExactDecimal.CreateChecked(12.5m).ToString());
    }

    [Fact]
    public void Generic_conversion_from_binary_floats_is_exact_when_the_value_fits_in_38_digits()
    {
        Assert.Equal("0.5", ExactDecimal.CreateChecked(0.5).ToString());
        Assert.Equal("-1.25", ExactDecimal.CreateChecked(-1.25f).ToString());
        Assert.Equal("0.0009765625", ExactDecimal.CreateChecked(Half.CreateChecked(0.0009765625)).ToString());
        Assert.Equal("9007199254740992", ExactDecimal.CreateChecked(9007199254740992.0).ToString());
        Assert.Equal("0", ExactDecimal.CreateChecked(-0.0).ToString());

        // 0.1 as a double is exactly 0.1000000000000000055511151231257827021181583404541015625: 55 digits.
        Assert.Throws<OverflowException>(() => ExactDecimal.CreateChecked(0.1));
        Assert.Equal("0.10000000000000000555111512312578270212", ExactDecimal.CreateSaturating(0.1).ToString());
        Assert.Equal("0.10000000000000000555111512312578270211", ExactDecimal.CreateTruncating(0.1).ToString());
        Assert.Equal("-0.10000000000000000555111512312578270211", ExactDecimal.CreateTruncating(-0.1).ToString());
        Assert.Equal("99999999999999997748809823456034029568", ExactDecimal.CreateChecked(1e38).ToString());
        Assert.Throws<OverflowException>(() => ExactDecimal.CreateChecked(1e39));
        Assert.Equal(ExactDecimal.MaxValue, ExactDecimal.CreateSaturating(1e39));
        Assert.Equal(ExactDecimal.MinValue, ExactDecimal.CreateTruncating(-1e300));
        Assert.Throws<OverflowException>(() => ExactDecimal.CreateChecked(double.NaN));
        Assert.Throws<OverflowException>(() => ExactDecimal.CreateChecked(double.PositiveInfinity));
        Assert.Equal(ExactDecimal.Zero, ExactDecimal.CreateSaturating(double.NaN));
        Assert.Equal(ExactDecimal.MaxValue, ExactDecimal.CreateSaturating(double.PositiveInfinity));
        Assert.Equal(ExactDecimal.MinValue, ExactDecimal.CreateSaturating(float.NegativeInfinity));
        Assert.Equal(ExactDecimal.Zero, ExactDecimal.CreateSaturating(double.Epsilon));
        Assert.Throws<OverflowException>(() => ExactDecimal.CreateChecked(double.Epsilon));
    }

    [Fact]
    public void Exact_float_conversions_agree_with_the_round_trip_text()
    {
        var random = new Random(23_202);
        for (int i = 0; i < 20_000; i++)
        {
            // A double with a short significand and a small exponent, so its exact value fits in 38 digits.
            double value = Math.ScaleB(random.Next(-(1 << 20), 1 << 20), random.Next(-18, 40));
            ExactDecimal exact = ExactDecimal.CreateChecked(value);

            Assert.Equal(value, double.Parse(exact.ToString(), CultureInfo.InvariantCulture));
            Assert.Equal(value, double.CreateChecked(exact));
        }
    }

    [Fact]
    public void Generic_conversion_to_integers_truncates_the_fraction_and_checks_the_range()
    {
        Assert.Equal(-2, int.CreateChecked(D("-2.99")));
        Assert.Equal(2L, long.CreateChecked(D("2.99")));
        Assert.Equal((byte)255, byte.CreateChecked(D("255.9")));
        Assert.Throws<OverflowException>(() => byte.CreateChecked(D("256")));
        Assert.Throws<OverflowException>(() => uint.CreateChecked(D("-1")));
        Assert.Equal(0u, uint.CreateChecked(D("-0.5")));
        Assert.Equal(byte.MaxValue, byte.CreateSaturating(D("1000")));
        Assert.Equal(byte.MinValue, byte.CreateTruncating(D("-1000")));
        Assert.Equal((Int128)BigInteger.Pow(10, 38) - 1, Int128.CreateChecked(ExactDecimal.MaxValue));
        Assert.Equal(BigInteger.Parse("-12345678901234567890"), BigInteger.CreateChecked(D("-12345678901234567890.99")));
    }

    [Fact]
    public void Generic_conversion_to_decimal_is_exact_when_checked_and_rounds_otherwise()
    {
        Assert.Equal(1.5m, decimal.CreateChecked(D("1.5")));
        Assert.Throws<OverflowException>(() => decimal.CreateChecked(D("0." + new string('3', 30))));
        Assert.Equal(0.3333333333333333333333333333m, decimal.CreateSaturating(D("0." + new string('3', 30))));
        Assert.Equal(0.6666666666666666666666666667m, decimal.CreateSaturating(D("0." + new string('6', 30))));
        Assert.Equal(0.6666666666666666666666666666m, decimal.CreateTruncating(D("0." + new string('6', 30))));
        Assert.Equal(decimal.MaxValue, decimal.CreateSaturating(ExactDecimal.MaxValue));
        Assert.Equal(decimal.MinValue, decimal.CreateTruncating(ExactDecimal.MinValue));
        Assert.Equal(12345678901234567890123456789m, decimal.CreateSaturating(D("12345678901234567890123456789.4")));
    }

    [Fact]
    public void Conversion_to_double_and_float_is_correctly_rounded()
    {
        var random = new Random(23_203);
        for (int i = 0; i < 30_000; i++)
        {
            BigInteger c = 0;
            int digits = random.Next(1, 39);
            for (int d = 0; d < digits; d++)
            {
                c = (c * 10) + random.Next(10);
            }

            var value = new ExactDecimal((Int128)(random.Next(2) == 0 ? -c : c), random.Next(0, 39));
            string text = value.ToString();

            // .NET Core 3.0 and later parse IEEE-compliantly (correctly rounded):
            // https://learn.microsoft.com/en-us/dotnet/core/compatibility/3.0#floating-point-formatting-and-parsing-behavior-changed
            Assert.Equal(double.Parse(text, CultureInfo.InvariantCulture), double.CreateChecked(value));
            Assert.Equal(float.Parse(text, CultureInfo.InvariantCulture), float.CreateChecked(value));
        }

        Assert.Equal(Half.MaxValue, Half.CreateChecked(D("65519.99")));
        Assert.Equal(Half.PositiveInfinity, Half.CreateChecked(D("65520")));
        Assert.Equal(Half.NegativeInfinity, Half.CreateSaturating(ExactDecimal.MinValue));
        Assert.Equal(1e38, double.CreateChecked(ExactDecimal.MaxValue));
    }

    [Fact]
    public void Every_finite_half_round_trips_and_every_midpoint_rounds_to_even()
    {
        for (int bits = 0; bits < 0x7C00; bits++)
        {
            Half h = BitConverter.UInt16BitsToHalf((ushort)bits);
            ExactDecimal exact = ExactDecimal.CreateChecked(h);

            Assert.Equal(bits, BitConverter.HalfToUInt16Bits(Half.CreateChecked(exact)));
            Assert.Equal(bits | 0x8000, bits == 0 ? 0x8000 : BitConverter.HalfToUInt16Bits(Half.CreateChecked(-exact)));

            // The midpoint between h and the next value up rounds to whichever has an even significand.
            Half next = BitConverter.UInt16BitsToHalf((ushort)(bits + 1));
            ExactDecimal upper = bits + 1 == 0x7C00 ? ExactDecimal.Parse("65536") : ExactDecimal.CreateChecked(next);
            ExactDecimal midpoint = (exact + upper) / ExactDecimal.CreateChecked(2);
            int expected = (bits & 1) == 0 ? bits : bits + 1;

            Assert.Equal(expected, BitConverter.HalfToUInt16Bits(Half.CreateChecked(midpoint)));
        }
    }
}
