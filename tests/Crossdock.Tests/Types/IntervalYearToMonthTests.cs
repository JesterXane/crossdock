using System.Text;
using Crossdock.Infrastructure.Types;

namespace Crossdock.Tests.Types;

public class IntervalYearToMonthTests
{
    [Theory]
    [InlineData(0, "0-0")]
    [InlineData(1, "0-1")]
    [InlineData(11, "0-11")]
    [InlineData(12, "1-0")]
    [InlineData(14, "1-2")]
    [InlineData(-1, "-0-1")]
    [InlineData(-14, "-1-2")]
    [InlineData(-24, "-2-0")]
    [InlineData(1200, "100-0")]
    [InlineData(int.MaxValue, "178956970-7")]
    [InlineData(int.MinValue, "-178956970-8")]
    [InlineData(-2147483639, "-178956969-11")]
    public void Formats_and_parses_its_canonical_text(int months, string text)
    {
        var value = new IntervalYearToMonth(months);

        Assert.Equal(text, value.ToString());
        Assert.Equal(text, value.ToString(null, null));
        Span<byte> utf8 = stackalloc byte[IntervalYearToMonth.MaxTextLength];
        Assert.True(value.TryFormat(utf8, out var bytes));
        Assert.Equal(text, Encoding.UTF8.GetString(utf8[..bytes]));

        Assert.Equal(value, IntervalYearToMonth.Parse(text));
        Assert.Equal(value, IntervalYearToMonth.Parse(Encoding.UTF8.GetBytes(text)));
        Assert.True(IntervalYearToMonth.TryParse(text, null, out var parsed));
        Assert.Equal(months, parsed.TotalMonths);
    }

    [Fact]
    public void Years_and_months_share_the_sign()
    {
        var value = new IntervalYearToMonth(-14);
        Assert.Equal(-1, value.Years);
        Assert.Equal(-2, value.Months);
        Assert.Equal(-14, value.TotalMonths);
        Assert.Equal(new IntervalYearToMonth(1, 2), new IntervalYearToMonth(14));
        Assert.Equal(new IntervalYearToMonth(-1, -2), value);
        Assert.Equal(new IntervalYearToMonth(1, -2), new IntervalYearToMonth(10));
        Assert.Throws<OverflowException>(() => new IntervalYearToMonth(int.MaxValue / 12, 12));
    }

    [Theory]
    [InlineData("")]
    [InlineData("1")]
    [InlineData("1-")]
    [InlineData("-1")]
    [InlineData("+1-2")]
    [InlineData("01-2")]
    [InlineData("1-02")]
    [InlineData("1-12")]
    [InlineData("1-99")]
    [InlineData("-0-0")]
    [InlineData("--1-2")]
    [InlineData("1--2")]
    [InlineData(" 1-2")]
    [InlineData("1-2 ")]
    [InlineData("1 -2")]
    [InlineData("1-2-3")]
    [InlineData("1.5-0")]
    [InlineData("a-1")]
    public void Parse_rejects_text_that_is_not_canonical(string text)
    {
        Assert.False(IntervalYearToMonth.TryParse(text, out _));
        Assert.False(IntervalYearToMonth.TryParse(Encoding.UTF8.GetBytes(text), out _));
        Assert.Throws<FormatException>(() => IntervalYearToMonth.Parse(text));
    }

    [Theory]
    [InlineData("178956970-8")]
    [InlineData("-178956970-9")]
    [InlineData("178956971-0")]
    [InlineData("99999999999999999999999-0")]
    public void Parse_reports_overflow_past_the_int_range(string text)
    {
        Assert.False(IntervalYearToMonth.TryParse(text, out _));
        Assert.Throws<OverflowException>(() => IntervalYearToMonth.Parse(text));
    }

    [Fact]
    public void Arithmetic_is_checked()
    {
        var a = new IntervalYearToMonth(14);
        var b = new IntervalYearToMonth(-20);
        Assert.Equal(new IntervalYearToMonth(-6), a + b);
        Assert.Equal(new IntervalYearToMonth(34), a - b);
        Assert.Equal(new IntervalYearToMonth(-14), -a);
        Assert.Equal(new IntervalYearToMonth(42), a * 3);
        Assert.Equal(new IntervalYearToMonth(-42), -3 * a);

        Assert.Throws<OverflowException>(() => IntervalYearToMonth.MaxValue + new IntervalYearToMonth(1));
        Assert.Throws<OverflowException>(() => IntervalYearToMonth.MinValue - new IntervalYearToMonth(1));
        Assert.Throws<OverflowException>(() => -IntervalYearToMonth.MinValue);
        Assert.Throws<OverflowException>(() => IntervalYearToMonth.MaxValue * 2);
        Assert.Throws<OverflowException>(() => 2 * IntervalYearToMonth.MinValue);
    }

    [Fact]
    public void Comparison_and_hash_follow_the_month_count()
    {
        var values = new[] { 5, -3, 0, int.MinValue, int.MaxValue, 12 }.Select(m => new IntervalYearToMonth(m)).Order().ToArray();
        Assert.Equal(new[] { int.MinValue, -3, 0, 5, 12, int.MaxValue }, values.Select(v => v.TotalMonths));
        Assert.True(new IntervalYearToMonth(1) > IntervalYearToMonth.Zero);
        Assert.True(new IntervalYearToMonth(-1) < IntervalYearToMonth.Zero);
        Assert.True(IntervalYearToMonth.Zero <= IntervalYearToMonth.Zero && IntervalYearToMonth.Zero >= IntervalYearToMonth.Zero);
        Assert.True(new IntervalYearToMonth(3) != new IntervalYearToMonth(4));
        Assert.Equal(new IntervalYearToMonth(7).GetHashCode(), IntervalYearToMonth.Parse("0-7").GetHashCode());
        Assert.Equal(1, IntervalYearToMonth.Zero.CompareTo(null));
        Assert.Throws<ArgumentException>(() => IntervalYearToMonth.Zero.CompareTo(1));
    }

    [Fact]
    public void Try_format_reports_a_short_destination_and_rejects_format_strings()
    {
        var value = new IntervalYearToMonth(-14);
        Span<char> small = stackalloc char[3];
        Assert.False(value.TryFormat(small, out var written));
        Assert.Equal(0, written);
        Assert.Throws<FormatException>(() => value.ToString("G", null));
    }

    [Fact]
    public void Formatting_and_parsing_spans_does_not_allocate()
    {
        var value = IntervalYearToMonth.MinValue;
        var chars = new char[IntervalYearToMonth.MaxTextLength];
        var bytes = new byte[IntervalYearToMonth.MaxTextLength];
        ReadOnlySpan<byte> utf8 = "-178956970-8"u8;
        var text = "-178956970-8".AsSpan();
        var total = 0L;
        for (var round = 0; round < 2; round++)
        {
            var before = GC.GetAllocatedBytesForCurrentThread();
            for (var i = 0; i < 100; i++)
            {
                value.TryFormat(chars, out _);
                value.TryFormat(bytes, out _);
                total += (long)IntervalYearToMonth.Parse(text).TotalMonths + IntervalYearToMonth.Parse(utf8).TotalMonths;
            }

            if (round == 1)
            {
                Assert.Equal(0, GC.GetAllocatedBytesForCurrentThread() - before);
            }
        }

        Assert.NotEqual(0, total);
    }

    [Fact]
    public void Random_values_round_trip()
    {
        var random = new Random(23);
        Span<char> buffer = stackalloc char[IntervalYearToMonth.MaxTextLength];
        for (var i = 0; i < 20_000; i++)
        {
            var months = random.Next(int.MinValue, int.MaxValue);
            var value = new IntervalYearToMonth(months);
            Assert.True(value.TryFormat(buffer, out var written));
            Assert.Equal(value, IntervalYearToMonth.Parse(buffer[..written]));
            var magnitude = Math.Abs((long)months);
            Assert.Equal($"{(months < 0 ? "-" : "")}{magnitude / 12}-{magnitude % 12}", buffer[..written].ToString());
        }
    }
}
