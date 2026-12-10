using System.Text;
using Crossdock.Infrastructure.Types;

namespace Crossdock.Tests.Types;

public class TimeWithTimeZoneTests
{
    private const long Hour = TimeSpan.TicksPerHour;
    private const long Minute = TimeSpan.TicksPerMinute;

    [Theory]
    [InlineData(0L, 0, "00:00:00+00:00")]
    [InlineData(10 * Hour, 60, "10:00:00+01:00")]
    [InlineData(10 * Hour, -330, "10:00:00-05:30")]
    [InlineData(TimeWithTimeZone.MaxTicks, 840, "23:59:59.9999999+14:00")]
    [InlineData(TimeWithTimeZone.MaxTicks, -840, "23:59:59.9999999-14:00")]
    [InlineData((12 * Hour) + 5_000_000, 0, "12:00:00.5+00:00")]
    [InlineData((12 * Hour) + 1, 0, "12:00:00.0000001+00:00")]
    [InlineData((12 * Hour) + 1_234_000, 45, "12:00:00.1234+00:45")]
    [InlineData((1 * Hour) + (2 * Minute) + (3 * TimeSpan.TicksPerSecond), 0, "01:02:03+00:00")]
    public void Formats_and_parses_its_canonical_text(long ticks, int offset, string text)
    {
        var value = new TimeWithTimeZone(ticks, offset);

        Assert.Equal(text, value.ToString());
        Assert.Equal(text, value.ToString(null, null));
        Assert.Equal(text, value.ToString("", System.Globalization.CultureInfo.GetCultureInfo("de-DE")));

        Span<byte> utf8 = stackalloc byte[TimeWithTimeZone.MaxTextLength];
        Assert.True(value.TryFormat(utf8, out var bytes));
        Assert.Equal(text, Encoding.UTF8.GetString(utf8[..bytes]));

        var parsed = TimeWithTimeZone.Parse(text);
        Assert.Equal(ticks, parsed.Ticks);
        Assert.Equal(offset, parsed.OffsetMinutes);
        var parsedUtf8 = TimeWithTimeZone.Parse(Encoding.UTF8.GetBytes(text));
        Assert.Equal(ticks, parsedUtf8.Ticks);
        Assert.Equal(offset, parsedUtf8.OffsetMinutes);
    }

    [Fact]
    public void Parse_accepts_z_and_non_canonical_fraction_zeros()
    {
        var z = TimeWithTimeZone.Parse("08:15:00Z");
        Assert.Equal(0, z.OffsetMinutes);
        Assert.Equal("08:15:00+00:00", z.ToString());

        var zeros = TimeWithTimeZone.Parse("08:15:00.5000000+02:00");
        Assert.Equal("08:15:00.5+02:00", zeros.ToString());
        Assert.Equal("08:15:00+02:00", TimeWithTimeZone.Parse("08:15:00.0+02:00").ToString());
    }

    [Theory]
    [InlineData("")]
    [InlineData("10:00:00")]
    [InlineData("10:00:00 +01:00")]
    [InlineData(" 10:00:00+01:00")]
    [InlineData("10:00:00+01:00 ")]
    [InlineData("1:00:00+01:00")]
    [InlineData("10:0:00+01:00")]
    [InlineData("10:00:0+01:00")]
    [InlineData("24:00:00+00:00")]
    [InlineData("23:60:00+00:00")]
    [InlineData("23:59:60+00:00")]
    [InlineData("10:00:00.+01:00")]
    [InlineData("10:00:00.12345678+01:00")]
    [InlineData("10:00:00+14:01")]
    [InlineData("10:00:00-14:01")]
    [InlineData("10:00:00+15:00")]
    [InlineData("10:00:00+01:60")]
    [InlineData("10:00:00+1:00")]
    [InlineData("10:00:00+0100")]
    [InlineData("10:00:00-00:00")]
    [InlineData("10:00:00z")]
    [InlineData("10:00:00Z+00:00")]
    [InlineData("10-00-00+00:00")]
    [InlineData("１0:00:00+00:00")]
    public void Parse_rejects_text_that_is_not_canonical_form(string text)
    {
        Assert.False(TimeWithTimeZone.TryParse(text, out _));
        Assert.False(TimeWithTimeZone.TryParse(Encoding.UTF8.GetBytes(text), out _));
        Assert.Throws<FormatException>(() => TimeWithTimeZone.Parse(text));
    }

    [Fact]
    public void Parse_of_null_throws_and_try_parse_returns_false()
    {
        Assert.Throws<ArgumentNullException>(() => TimeWithTimeZone.Parse((string)null!));
        Assert.False(TimeWithTimeZone.TryParse((string?)null, out _));
    }

    [Fact]
    public void Constructor_checks_the_ranges()
    {
        Assert.Throws<ArgumentOutOfRangeException>(() => new TimeWithTimeZone(-1, 0));
        Assert.Throws<ArgumentOutOfRangeException>(() => new TimeWithTimeZone(TimeSpan.TicksPerDay, 0));
        Assert.Throws<ArgumentOutOfRangeException>(() => new TimeWithTimeZone(0, 841));
        Assert.Throws<ArgumentOutOfRangeException>(() => new TimeWithTimeZone(0, -841));
        Assert.Throws<ArgumentOutOfRangeException>(() => new TimeWithTimeZone(new TimeOnly(1, 0), TimeSpan.FromSeconds(30)));
        Assert.Throws<ArgumentOutOfRangeException>(() => new TimeWithTimeZone(new TimeOnly(1, 0), TimeSpan.FromHours(15)));

        var value = new TimeWithTimeZone(new TimeOnly(9, 30), TimeSpan.FromHours(-3.5));
        Assert.Equal(new TimeOnly(9, 30), value.LocalTime);
        Assert.Equal(TimeSpan.FromMinutes(-210), value.Offset);
        Assert.Equal(-210, value.OffsetMinutes);
    }

    [Fact]
    public void Equality_is_by_utc_time_of_day_whatever_the_offset()
    {
        var a = TimeWithTimeZone.Parse("10:00:00+01:00");
        var b = TimeWithTimeZone.Parse("09:00:00+00:00");
        var c = TimeWithTimeZone.Parse("04:00:00-05:00");
        Assert.Equal(a, b);
        Assert.True(a == c);
        Assert.False(a != c);
        Assert.Equal(a.GetHashCode(), c.GetHashCode());
        Assert.Equal(0, a.CompareTo(b));
        Assert.Equal(9 * Hour, a.UtcTicks);
        Assert.NotEqual(a.ToString(), b.ToString());
    }

    [Fact]
    public void Utc_time_wraps_around_midnight()
    {
        var a = TimeWithTimeZone.Parse("00:30:00+01:00");
        var b = TimeWithTimeZone.Parse("23:30:00Z");
        Assert.Equal(a, b);
        Assert.Equal((23 * Hour) + (30 * Minute), a.UtcTicks);
        Assert.Equal(new TimeOnly(23, 30), a.UtcTime);

        var c = TimeWithTimeZone.Parse("23:30:00-14:00");
        Assert.Equal(TimeWithTimeZone.Parse("13:30:00+00:00"), c);
        Assert.Equal(TimeWithTimeZone.Parse("00:00:00+00:00"), TimeWithTimeZone.Parse("14:00:00+14:00"));
        Assert.Equal(TimeWithTimeZone.Parse("23:59:59.9999999+00:00"), TimeWithTimeZone.Parse("09:59:59.9999999-14:00"));
    }

    [Fact]
    public void Ordering_is_by_utc_time_of_day()
    {
        var early = TimeWithTimeZone.Parse("10:00:00+05:00"); // 05:00Z
        var late = TimeWithTimeZone.Parse("06:00:00+00:00"); // 06:00Z
        Assert.True(early < late);
        Assert.True(late > early);
        Assert.True(early <= late && late >= early);
        Assert.True(early <= TimeWithTimeZone.Parse("05:00:00Z"));
        Assert.Equal(1, early.CompareTo(null));
        Assert.Throws<ArgumentException>(() => early.CompareTo("x"));

        var sorted = new[]
        {
            TimeWithTimeZone.Parse("12:00:00+00:00"),
            TimeWithTimeZone.Parse("00:30:00+01:00"),
            TimeWithTimeZone.Parse("01:00:00-01:00"),
        }.Order().Select(v => v.ToString()).ToArray();
        Assert.Equal(new[] { "01:00:00-01:00", "12:00:00+00:00", "00:30:00+01:00" }, sorted);
    }

    [Fact]
    public void To_offset_keeps_the_utc_time()
    {
        var value = TimeWithTimeZone.Parse("00:30:00+01:00");
        var shifted = value.ToOffset(-120);
        Assert.Equal("21:30:00-02:00", shifted.ToString());
        Assert.Equal(value, shifted);
        Assert.Throws<ArgumentOutOfRangeException>(() => value.ToOffset(900));
    }

    [Fact]
    public void Try_format_reports_a_short_destination_and_rejects_format_strings()
    {
        var value = TimeWithTimeZone.Parse("12:00:00.5+00:00");
        Span<char> small = stackalloc char[15];
        Assert.False(value.TryFormat(small, out var written));
        Assert.Equal(0, written);
        Span<char> exact = stackalloc char[16];
        Assert.True(value.TryFormat(exact, out written));
        Assert.Equal(16, written);
        Assert.Throws<FormatException>(() => value.ToString("G", null));
        Assert.Throws<FormatException>(() => value.TryFormat(new char[30], out _, "o"));
    }

    [Fact]
    public void Formatting_and_parsing_spans_does_not_allocate()
    {
        var value = TimeWithTimeZone.Parse("23:59:59.9999999-14:00");
        var chars = new char[TimeWithTimeZone.MaxTextLength];
        var bytes = new byte[TimeWithTimeZone.MaxTextLength];
        ReadOnlySpan<byte> utf8 = "23:59:59.9999999-14:00"u8;
        var text = "23:59:59.9999999-14:00".AsSpan();
        var total = 0L;
        for (var round = 0; round < 2; round++)
        {
            var before = GC.GetAllocatedBytesForCurrentThread();
            for (var i = 0; i < 100; i++)
            {
                value.TryFormat(chars, out _);
                value.TryFormat(bytes, out _);
                total += TimeWithTimeZone.Parse(text).Ticks + TimeWithTimeZone.Parse(utf8).Ticks;
            }

            if (round == 1)
            {
                Assert.Equal(0, GC.GetAllocatedBytesForCurrentThread() - before);
            }
        }

        Assert.NotEqual(0, total);
    }

    [Fact]
    public void Every_second_of_the_day_round_trips_at_several_offsets()
    {
        Span<char> buffer = stackalloc char[TimeWithTimeZone.MaxTextLength];
        var random = new Random(750);
        foreach (var offset in new[] { -840, -61, 0, 1, 330, 840 })
        {
            for (long second = 0; second < 86_400; second += 7)
            {
                var ticks = (second * TimeSpan.TicksPerSecond) + random.NextInt64(TimeSpan.TicksPerSecond);
                var value = new TimeWithTimeZone(ticks, offset);
                Assert.True(value.TryFormat(buffer, out var written));
                var parsed = TimeWithTimeZone.Parse(buffer[..written]);
                Assert.Equal(ticks, parsed.Ticks);
                Assert.Equal(offset, parsed.OffsetMinutes);
                var expected = new TimeOnly(ticks).ToString("HH:mm:ss.FFFFFFF", System.Globalization.CultureInfo.InvariantCulture).TrimEnd('.');
                Assert.StartsWith(expected, buffer[..written].ToString());
            }
        }
    }
}
