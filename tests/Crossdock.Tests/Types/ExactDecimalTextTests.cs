using System.Globalization;
using System.Numerics;
using System.Text;
using Crossdock.Infrastructure.Types;

namespace Crossdock.Tests.Types;

public class ExactDecimalTextTests
{
    [Theory]
    [InlineData("0", 0L, 0)]
    [InlineData("0.00", 0L, 2)]
    [InlineData("12.50", 1250L, 2)]
    [InlineData("-12.50", -1250L, 2)]
    [InlineData("0.05", 5L, 2)]
    [InlineData("-0.05", -5L, 2)]
    [InlineData("100", 100L, 0)]
    [InlineData("99999999999999999999999999999999999999", null, 0)]
    [InlineData("0.00000000000000000000000000000000000001", 1L, 38)]
    [InlineData("0.00000000000000000000000000000000000000", 0L, 38)]
    [InlineData("9999999999999999999.9999999999999999999", null, 19)]
    public void Canonical_text_parses_with_its_written_scale_and_formats_back_identically(string text, long? coefficient, int scale)
    {
        ExactDecimal value = ExactDecimal.Parse(text);

        Assert.Equal(scale, value.Scale);
        if (coefficient is long c)
        {
            Assert.Equal((Int128)c, value.Coefficient);
        }

        Assert.Equal(text, value.ToString());
        Assert.Equal(value, ExactDecimal.Parse(Encoding.UTF8.GetBytes(text)));
        Assert.Equal(text, ExactDecimal.Parse(Encoding.UTF8.GetBytes(text)).ToString());
    }

    [Theory]
    [InlineData("")]
    [InlineData("-")]
    [InlineData("+1")]
    [InlineData("1e5")]
    [InlineData("1E5")]
    [InlineData("1.5e-3")]
    [InlineData("01")]
    [InlineData("00")]
    [InlineData("-01.5")]
    [InlineData(" 1")]
    [InlineData("1 ")]
    [InlineData("1\t")]
    [InlineData(".5")]
    [InlineData("5.")]
    [InlineData("-.5")]
    [InlineData("1,000")]
    [InlineData("1_000")]
    [InlineData("1.2.3")]
    [InlineData("--1")]
    [InlineData("-0")]
    [InlineData("-0.00")]
    [InlineData("NaN")]
    [InlineData("Infinity")]
    [InlineData("0x10")]
    [InlineData("١")] // ARABIC-INDIC DIGIT ONE
    [InlineData("１")] // FULLWIDTH DIGIT ONE
    [InlineData("1٠")]
    [InlineData("−1")] // MINUS SIGN
    [InlineData("1,5")]
    public void Text_that_is_not_canonical_is_rejected(string text)
    {
        Assert.False(ExactDecimal.TryParse(text, out _));
        Assert.False(ExactDecimal.TryParse(Encoding.UTF8.GetBytes(text), out _));
        Assert.Throws<FormatException>(() => ExactDecimal.Parse(text));
        Assert.Throws<FormatException>(() => ExactDecimal.Parse(Encoding.UTF8.GetBytes(text)));
    }

    [Fact]
    public void Non_ascii_bytes_are_rejected_in_UTF_8()
    {
        Assert.False(ExactDecimal.TryParse(new byte[] { 0x31, 0xB1 }, out _));
        Assert.False(ExactDecimal.TryParse(new byte[] { 0xC2, 0xB9 }, out _));
    }

    [Theory]
    [InlineData("100000000000000000000000000000000000000")] // 39 digits
    [InlineData("-100000000000000000000000000000000000000")]
    [InlineData("1.00000000000000000000000000000000000000")] // 39 significant digits
    [InlineData("0.000000000000000000000000000000000000001")] // scale 39
    [InlineData("0.000000000000000000000000000000000000000")] // zero at scale 39
    public void Text_beyond_38_digits_or_scale_38_overflows(string text)
    {
        Assert.False(ExactDecimal.TryParse(text, out _));
        Assert.Throws<OverflowException>(() => ExactDecimal.Parse(text));
        Assert.Throws<OverflowException>(() => ExactDecimal.Parse(Encoding.UTF8.GetBytes(text)));
    }

    [Fact]
    public void Null_text_is_rejected()
    {
        Assert.False(ExactDecimal.TryParse((string?)null, out _));
        Assert.Throws<ArgumentNullException>(() => ExactDecimal.Parse((string)null!));
    }

    [Fact]
    public void Every_random_value_round_trips_through_UTF_16_and_UTF_8_text()
    {
        var random = new Random(23_101);
        Span<char> chars = stackalloc char[ExactDecimal.MaxTextLength];
        Span<byte> bytes = stackalloc byte[ExactDecimal.MaxTextLength];
        for (int i = 0; i < 50_000; i++)
        {
            BigInteger c = 0;
            int digits = random.Next(1, 39);
            for (int d = 0; d < digits; d++)
            {
                c = (c * 10) + random.Next(10);
            }

            var value = new ExactDecimal((Int128)(random.Next(2) == 0 ? -c : c), random.Next(0, 39));

            Assert.True(value.TryFormat(chars, out int charCount));
            Assert.True(value.TryFormat(bytes, out int byteCount));
            Assert.Equal(charCount, byteCount);
            Assert.Equal(value.ToString(), new string(chars[..charCount]));
            Assert.Equal(value.ToString(), Encoding.ASCII.GetString(bytes[..byteCount]));

            ExactDecimal back = ExactDecimal.Parse(chars[..charCount]);
            Assert.Equal(value.Coefficient, back.Coefficient);
            Assert.Equal(value.Scale, back.Scale);
            Assert.Equal(value.Coefficient, ExactDecimal.Parse(bytes[..byteCount]).Coefficient);

            // The canonical text of a value that fits in decimal is decimal's invariant text.
            if (value.Scale <= 28 && BigInteger.Abs(c) < (BigInteger.One << 96))
            {
                Assert.Equal(((decimal)value).ToString(CultureInfo.InvariantCulture), value.ToString());
            }
        }
    }

    [Fact]
    public void Formatting_into_a_short_buffer_returns_false_and_writes_nothing()
    {
        var value = ExactDecimal.Parse("-12.50");
        Span<char> chars = stackalloc char[6];
        Span<byte> bytes = stackalloc byte[6];

        Assert.False(value.TryFormat(chars[..5], out int charCount));
        Assert.Equal(0, charCount);
        Assert.False(value.TryFormat(bytes[..5], out int byteCount));
        Assert.Equal(0, byteCount);
        Assert.True(value.TryFormat(chars, out charCount));
        Assert.Equal("-12.50", new string(chars[..charCount]));
        Assert.True(value.TryFormat(bytes, out byteCount));
        Assert.Equal(6, byteCount);
    }

    [Fact]
    public void Parsing_and_formatting_spans_allocate_nothing()
    {
        ReadOnlySpan<byte> utf8 = "-123456789012345678901234567.12345678901"u8;
        ReadOnlySpan<char> utf16 = "-123456789012345678901234567.12345678901";
        Span<char> chars = stackalloc char[ExactDecimal.MaxTextLength];
        Span<byte> bytes = stackalloc byte[ExactDecimal.MaxTextLength];

        // Warm up so JIT work and static initialization are not counted.
        RoundTrip(utf8, utf16, chars, bytes);
        long before = GC.GetAllocatedBytesForCurrentThread();
        for (int i = 0; i < 1000; i++)
        {
            RoundTrip(utf8, utf16, chars, bytes);
        }

        long allocated = GC.GetAllocatedBytesForCurrentThread() - before;

        Assert.Equal(0, allocated);
    }

    private static void RoundTrip(ReadOnlySpan<byte> utf8, ReadOnlySpan<char> utf16, Span<char> chars, Span<byte> bytes)
    {
        if (!ExactDecimal.TryParse(utf8, out ExactDecimal a) || !ExactDecimal.TryParse(utf16, out ExactDecimal b)
            || !a.TryFormat(chars, out _) || !b.TryFormat(bytes, out _) || ExactDecimal.TryParse("1e5".AsSpan(), out _))
        {
            throw new InvalidOperationException("round trip failed");
        }
    }

    [Fact]
    public void Only_a_null_or_empty_format_is_accepted_and_the_provider_is_ignored()
    {
        var value = ExactDecimal.Parse("-1234.50");
        char[] chars = new char[20];

        Assert.Equal("-1234.50", value.ToString(null, new CultureInfo("de-DE")));
        Assert.Equal("-1234.50", value.ToString("", CultureInfo.InvariantCulture));
        Assert.Equal("-1234.50", string.Format(new CultureInfo("fr-FR"), "{0}", value));
        Assert.Equal("-1234.50", $"{value}");
        Assert.Throws<FormatException>(() => value.ToString("N2", CultureInfo.InvariantCulture));
        Assert.Throws<FormatException>(() => value.TryFormat(chars, out _, "G"));
        Assert.Equal(value, ExactDecimal.Parse("-1234.50", new CultureInfo("de-DE")));
        Assert.Equal(value, ExactDecimal.Parse("-1234.50", NumberStyles.Any, new CultureInfo("de-DE")));
        Assert.Throws<FormatException>(() => ExactDecimal.Parse("-1234,50", new CultureInfo("de-DE")));
        Assert.True(ExactDecimal.TryParse("-1234.50".AsSpan(), NumberStyles.None, null, out ExactDecimal parsed));
        Assert.Equal(value, parsed);
    }

    [Fact]
    public void Generic_parsing_through_the_interfaces_uses_the_canonical_grammar()
    {
        Assert.Equal("12.50", ParseVia<ExactDecimal>("12.50").ToString());
        Assert.Equal("12.50", ParseUtf8Via<ExactDecimal>("12.50"u8.ToArray()).ToString());
        Assert.Throws<FormatException>(() => ParseVia<ExactDecimal>("+12.50"));
    }

    private static T ParseVia<T>(string text)
        where T : INumberBase<T> => T.Parse(text, NumberStyles.Number, CultureInfo.InvariantCulture);

    private static T ParseUtf8Via<T>(byte[] text)
        where T : IUtf8SpanParsable<T> => T.Parse(text, CultureInfo.InvariantCulture);
}
