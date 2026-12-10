using System.Diagnostics.CodeAnalysis;
using System.Numerics;

namespace Crossdock.Infrastructure.Types;

/// <summary>
/// A CrossDB <c>TIME WITH TIME ZONE</c> value: a local time of day in 100-nanosecond ticks since midnight and the
/// UTC offset it was given with, in whole minutes (wiki CrossDB-Storage-Format, "Values and types (DB 23)").
/// </summary>
/// <remarks>
/// <para>A tick is 100 nanoseconds, the unit of <see cref="TimeOnly.Ticks"/>
/// (<see href="https://learn.microsoft.com/en-us/dotnet/api/system.timeonly.ticks"/>). The local ticks run from 0 to
/// 863,999,999,999 and the offset from −840 to 840 minutes, the ±14 hours that <see cref="DateTimeOffset"/> allows
/// (<see href="https://learn.microsoft.com/en-us/dotnet/api/system.datetimeoffset.offset"/>).</para>
/// <para>Equality, ordering and the hash code use the UTC time of day only (<see cref="UtcTicks"/>), so
/// <c>10:00:00+01:00</c> equals <c>09:00:00+00:00</c>; this follows the spec's Equality paragraph, where two values are equal when
/// they are the same instant whatever their offsets. The offset is kept for display.</para>
/// <para>The canonical text is <c>hh:mm:ss[.fffffff]±hh:mm</c>, with trailing fraction zeros removed and <c>+00:00</c> for a
/// zero offset. Formatting and parsing are invariant: any <see cref="IFormatProvider"/> is ignored, and the only format
/// accepted is null or empty (the canonical text); any other format string throws <see cref="FormatException"/>.</para>
/// </remarks>
public readonly struct TimeWithTimeZone :
    IEquatable<TimeWithTimeZone>,
    IComparable<TimeWithTimeZone>,
    IComparable,
    IComparisonOperators<TimeWithTimeZone, TimeWithTimeZone, bool>,
    ISpanFormattable,
    IUtf8SpanFormattable,
    ISpanParsable<TimeWithTimeZone>,
    IUtf8SpanParsable<TimeWithTimeZone>
{
    /// <summary>The number of ticks in one day: 24 × 60 × 60 × 10,000,000 (<see cref="TimeSpan.TicksPerDay"/>).</summary>
    public const long TicksPerDay = TimeSpan.TicksPerDay;

    /// <summary>The largest local tick count, 863,999,999,999 (<see cref="TimeOnly.MaxValue"/>).</summary>
    public const long MaxTicks = TicksPerDay - 1;

    /// <summary>The largest offset magnitude in minutes, 840 (14 hours), as <see cref="DateTimeOffset"/> allows.</summary>
    public const short MaxOffsetMinutes = 840;

    /// <summary>The longest canonical text: <c>hh:mm:ss.fffffff+hh:mm</c>, 22 characters.</summary>
    public const int MaxTextLength = 22;

    private const long TicksPerMinute = TimeSpan.TicksPerMinute;

    private readonly long _ticks;
    private readonly short _offsetMinutes;

    /// <summary>Creates a value from local ticks since midnight and an offset in minutes.</summary>
    /// <exception cref="ArgumentOutOfRangeException"><paramref name="ticks"/> is outside 0 to <see cref="MaxTicks"/>, or
    /// <paramref name="offsetMinutes"/> is outside −840 to 840.</exception>
    public TimeWithTimeZone(long ticks, int offsetMinutes)
    {
        ArgumentOutOfRangeException.ThrowIfNegative(ticks);
        ArgumentOutOfRangeException.ThrowIfGreaterThan(ticks, MaxTicks);
        ArgumentOutOfRangeException.ThrowIfLessThan(offsetMinutes, -MaxOffsetMinutes);
        ArgumentOutOfRangeException.ThrowIfGreaterThan(offsetMinutes, (int)MaxOffsetMinutes);
        _ticks = ticks;
        _offsetMinutes = (short)offsetMinutes;
    }

    /// <summary>Creates a value from a local time and an offset.</summary>
    /// <exception cref="ArgumentOutOfRangeException"><paramref name="offset"/> is not a whole number of minutes, or is
    /// beyond ±14 hours.</exception>
    public TimeWithTimeZone(TimeOnly localTime, TimeSpan offset)
        : this(localTime.Ticks, OffsetToMinutes(offset))
    {
    }

    /// <summary>The local time of day, in ticks since midnight (0 to <see cref="MaxTicks"/>).</summary>
    public long Ticks => _ticks;

    /// <summary>The offset from UTC, in minutes (−840 to 840).</summary>
    public int OffsetMinutes => _offsetMinutes;

    /// <summary>The local time of day.</summary>
    public TimeOnly LocalTime => new(_ticks);

    /// <summary>The offset from UTC.</summary>
    public TimeSpan Offset => TimeSpan.FromMinutes(_offsetMinutes);

    /// <summary>The UTC time of day in ticks: (local ticks − offset) modulo one day, from 0 to <see cref="MaxTicks"/>.</summary>
    public long UtcTicks
    {
        get
        {
            var utc = (_ticks - (_offsetMinutes * TicksPerMinute)) % TicksPerDay;
            return utc < 0 ? utc + TicksPerDay : utc;
        }
    }

    /// <summary>The UTC time of day.</summary>
    public TimeOnly UtcTime => new(UtcTicks);

    /// <summary>The same UTC time of day expressed at another offset.</summary>
    /// <exception cref="ArgumentOutOfRangeException"><paramref name="offsetMinutes"/> is outside −840 to 840.</exception>
    public TimeWithTimeZone ToOffset(int offsetMinutes)
    {
        ArgumentOutOfRangeException.ThrowIfLessThan(offsetMinutes, -MaxOffsetMinutes);
        ArgumentOutOfRangeException.ThrowIfGreaterThan(offsetMinutes, (int)MaxOffsetMinutes);
        var local = (UtcTicks + (offsetMinutes * TicksPerMinute)) % TicksPerDay;
        if (local < 0)
        {
            local += TicksPerDay;
        }

        return new TimeWithTimeZone(local, offsetMinutes);
    }

    private static int OffsetToMinutes(TimeSpan offset)
    {
        if (offset.Ticks % TicksPerMinute != 0)
        {
            throw new ArgumentOutOfRangeException(nameof(offset), offset, "The offset must be a whole number of minutes.");
        }

        var minutes = offset.Ticks / TicksPerMinute;
        if (minutes < -MaxOffsetMinutes || minutes > MaxOffsetMinutes)
        {
            throw new ArgumentOutOfRangeException(nameof(offset), offset, "The offset must be within ±14 hours.");
        }

        return (int)minutes;
    }

    /// <inheritdoc/>
    public bool Equals(TimeWithTimeZone other) => UtcTicks == other.UtcTicks;

    /// <inheritdoc/>
    public override bool Equals([NotNullWhen(true)] object? obj) => obj is TimeWithTimeZone other && Equals(other);

    /// <summary>A hash of the UTC time of day, consistent with <see cref="Equals(TimeWithTimeZone)"/>.</summary>
    public override int GetHashCode() => UtcTicks.GetHashCode();

    /// <summary>Compares by UTC time of day only.</summary>
    public int CompareTo(TimeWithTimeZone other) => UtcTicks.CompareTo(other.UtcTicks);

    /// <inheritdoc/>
    public int CompareTo(object? obj) => obj switch
    {
        null => 1,
        TimeWithTimeZone other => CompareTo(other),
        _ => throw new ArgumentException($"Object must be of type {nameof(TimeWithTimeZone)}.", nameof(obj)),
    };

    /// <summary>True when both are the same UTC time of day.</summary>
    public static bool operator ==(TimeWithTimeZone left, TimeWithTimeZone right) => left.Equals(right);

    /// <summary>True when they are different UTC times of day.</summary>
    public static bool operator !=(TimeWithTimeZone left, TimeWithTimeZone right) => !left.Equals(right);

    /// <summary>Compares by UTC time of day.</summary>
    public static bool operator <(TimeWithTimeZone left, TimeWithTimeZone right) => left.CompareTo(right) < 0;

    /// <summary>Compares by UTC time of day.</summary>
    public static bool operator >(TimeWithTimeZone left, TimeWithTimeZone right) => left.CompareTo(right) > 0;

    /// <summary>Compares by UTC time of day.</summary>
    public static bool operator <=(TimeWithTimeZone left, TimeWithTimeZone right) => left.CompareTo(right) <= 0;

    /// <summary>Compares by UTC time of day.</summary>
    public static bool operator >=(TimeWithTimeZone left, TimeWithTimeZone right) => left.CompareTo(right) >= 0;

    /// <summary>The canonical text, <c>hh:mm:ss[.fffffff]±hh:mm</c>.</summary>
    public override string ToString()
    {
        Span<char> buffer = stackalloc char[MaxTextLength];
        Write(buffer, out var written);
        return new string(buffer[..written]);
    }

    /// <summary>The canonical text. <paramref name="format"/> must be null or empty; <paramref name="formatProvider"/> is ignored.</summary>
    /// <exception cref="FormatException"><paramref name="format"/> is neither null nor empty.</exception>
    public string ToString(string? format, IFormatProvider? formatProvider)
    {
        CheckFormat(format);
        return ToString();
    }

    /// <summary>Writes the canonical text as UTF-16. Allocation-free.</summary>
    /// <exception cref="FormatException"><paramref name="format"/> is not empty.</exception>
    public bool TryFormat(Span<char> destination, out int charsWritten, ReadOnlySpan<char> format = default, IFormatProvider? provider = null)
    {
        CheckFormat(format);
        if (destination.Length < Length())
        {
            charsWritten = 0;
            return false;
        }

        Write(destination, out charsWritten);
        return true;
    }

    /// <summary>Writes the canonical text as UTF-8. Allocation-free.</summary>
    /// <exception cref="FormatException"><paramref name="format"/> is not empty.</exception>
    public bool TryFormat(Span<byte> utf8Destination, out int bytesWritten, ReadOnlySpan<char> format = default, IFormatProvider? provider = null)
    {
        CheckFormat(format);
        if (utf8Destination.Length < Length())
        {
            bytesWritten = 0;
            return false;
        }

        Write(utf8Destination, out bytesWritten);
        return true;
    }

    private static void CheckFormat(ReadOnlySpan<char> format)
    {
        if (!format.IsEmpty)
        {
            throw new FormatException("TimeWithTimeZone has only its canonical text format; pass a null or empty format.");
        }
    }

    private int Length()
    {
        var fraction = _ticks % TimeSpan.TicksPerSecond;
        var digits = 0;
        if (fraction != 0)
        {
            digits = 7;
            while (fraction % 10 == 0)
            {
                fraction /= 10;
                digits--;
            }

            digits++; // the point
        }

        return 8 + digits + 6;
    }

    private void Write<T>(Span<T> destination, out int written)
        where T : unmanaged, IBinaryInteger<T>
    {
        var seconds = _ticks / TimeSpan.TicksPerSecond;
        var fraction = _ticks % TimeSpan.TicksPerSecond;
        var i = 0;
        Two(destination, ref i, (int)(seconds / 3600));
        destination[i++] = T.CreateTruncating((uint)':');
        Two(destination, ref i, (int)(seconds / 60 % 60));
        destination[i++] = T.CreateTruncating((uint)':');
        Two(destination, ref i, (int)(seconds % 60));
        if (fraction != 0)
        {
            destination[i++] = T.CreateTruncating((uint)'.');
            var digits = 7;
            while (fraction % 10 == 0)
            {
                fraction /= 10;
                digits--;
            }

            for (var d = digits - 1; d >= 0; d--)
            {
                destination[i + d] = T.CreateTruncating((uint)('0' + (fraction % 10)));
                fraction /= 10;
            }

            i += digits;
        }

        var offset = (int)_offsetMinutes;
        destination[i++] = T.CreateTruncating((uint)(offset < 0 ? '-' : '+'));
        offset = Math.Abs(offset);
        Two(destination, ref i, offset / 60);
        destination[i++] = T.CreateTruncating((uint)':');
        Two(destination, ref i, offset % 60);
        written = i;
    }

    private static void Two<T>(Span<T> destination, ref int i, int value)
        where T : unmanaged, IBinaryInteger<T>
    {
        destination[i++] = T.CreateTruncating((uint)('0' + (value / 10)));
        destination[i++] = T.CreateTruncating((uint)('0' + (value % 10)));
    }

    /// <summary>
    /// Parses <c>hh:mm:ss[.f…]±hh:mm</c> or <c>hh:mm:ss[.f…]Z</c>: two-digit fields, hours 00–23, minutes and seconds 00–59
    /// (no leap second), 1 to 7 fraction digits (trailing zeros allowed), an offset of at most ±14:00 with minutes 00–59,
    /// <c>Z</c> for a zero offset, no whitespace. <c>-00:00</c> is rejected. Allocation-free.
    /// </summary>
    /// <exception cref="FormatException">The text is not in that form.</exception>
    public static TimeWithTimeZone Parse(ReadOnlySpan<char> s) =>
        TryParseCore(s, out var result) ? result : throw new FormatException("Not a valid TIME WITH TIME ZONE text.");

    /// <summary>Parses UTF-8 text in the form <see cref="Parse(ReadOnlySpan{char})"/> accepts.</summary>
    /// <exception cref="FormatException">The text is not in that form.</exception>
    public static TimeWithTimeZone Parse(ReadOnlySpan<byte> utf8Text) =>
        TryParseCore(utf8Text, out var result) ? result : throw new FormatException("Not a valid TIME WITH TIME ZONE text.");

    /// <summary>Parses text in the form <see cref="Parse(ReadOnlySpan{char})"/> accepts.</summary>
    /// <exception cref="ArgumentNullException"><paramref name="s"/> is null.</exception>
    /// <exception cref="FormatException">The text is not in that form.</exception>
    public static TimeWithTimeZone Parse(string s)
    {
        ArgumentNullException.ThrowIfNull(s);
        return Parse(s.AsSpan());
    }

    /// <inheritdoc cref="Parse(string)"/>
    public static TimeWithTimeZone Parse(string s, IFormatProvider? provider) => Parse(s);

    /// <inheritdoc cref="Parse(ReadOnlySpan{char})"/>
    public static TimeWithTimeZone Parse(ReadOnlySpan<char> s, IFormatProvider? provider) => Parse(s);

    /// <inheritdoc cref="Parse(ReadOnlySpan{byte})"/>
    public static TimeWithTimeZone Parse(ReadOnlySpan<byte> utf8Text, IFormatProvider? provider) => Parse(utf8Text);

    /// <summary>Tries to parse; returns false instead of throwing.</summary>
    public static bool TryParse(ReadOnlySpan<char> s, out TimeWithTimeZone result) => TryParseCore(s, out result);

    /// <summary>Tries to parse UTF-8 text; returns false instead of throwing.</summary>
    public static bool TryParse(ReadOnlySpan<byte> utf8Text, out TimeWithTimeZone result) => TryParseCore(utf8Text, out result);

    /// <summary>Tries to parse; returns false for null or invalid text.</summary>
    public static bool TryParse([NotNullWhen(true)] string? s, out TimeWithTimeZone result)
    {
        if (s is null)
        {
            result = default;
            return false;
        }

        return TryParseCore(s.AsSpan(), out result);
    }

    /// <inheritdoc cref="TryParse(string, out TimeWithTimeZone)"/>
    public static bool TryParse([NotNullWhen(true)] string? s, IFormatProvider? provider, out TimeWithTimeZone result) => TryParse(s, out result);

    /// <inheritdoc cref="TryParse(ReadOnlySpan{char}, out TimeWithTimeZone)"/>
    public static bool TryParse(ReadOnlySpan<char> s, IFormatProvider? provider, out TimeWithTimeZone result) => TryParseCore(s, out result);

    /// <inheritdoc cref="TryParse(ReadOnlySpan{byte}, out TimeWithTimeZone)"/>
    public static bool TryParse(ReadOnlySpan<byte> utf8Text, IFormatProvider? provider, out TimeWithTimeZone result) => TryParseCore(utf8Text, out result);

    private static bool TryParseCore<T>(ReadOnlySpan<T> s, out TimeWithTimeZone result)
        where T : unmanaged, IBinaryInteger<T>
    {
        result = default;
        var i = 0;
        if (!ReadTwo(s, ref i, out var hours) || hours > 23 || !Expect(s, ref i, ':')
            || !ReadTwo(s, ref i, out var minutes) || minutes > 59 || !Expect(s, ref i, ':')
            || !ReadTwo(s, ref i, out var seconds) || seconds > 59)
        {
            return false;
        }

        long fraction = 0;
        if (i < s.Length && Char(s[i]) == '.')
        {
            i++;
            var digits = 0;
            while (i < s.Length && IsDigit(Char(s[i])))
            {
                if (digits == 7)
                {
                    return false;
                }

                fraction = (fraction * 10) + (Char(s[i]) - '0');
                digits++;
                i++;
            }

            if (digits == 0)
            {
                return false;
            }

            for (; digits < 7; digits++)
            {
                fraction *= 10;
            }
        }

        if (i >= s.Length)
        {
            return false;
        }

        int offset;
        var sign = Char(s[i++]);
        if (sign == 'Z')
        {
            offset = 0;
        }
        else if (sign is '+' or '-')
        {
            if (!ReadTwo(s, ref i, out var offsetHours) || !Expect(s, ref i, ':')
                || !ReadTwo(s, ref i, out var offsetMinutes) || offsetMinutes > 59)
            {
                return false;
            }

            offset = (offsetHours * 60) + offsetMinutes;
            if (offset > MaxOffsetMinutes || (sign == '-' && offset == 0))
            {
                return false;
            }

            if (sign == '-')
            {
                offset = -offset;
            }
        }
        else
        {
            return false;
        }

        if (i != s.Length)
        {
            return false;
        }

        var ticks = (((hours * 3600L) + (minutes * 60L) + seconds) * TimeSpan.TicksPerSecond) + fraction;
        result = new TimeWithTimeZone(ticks, offset);
        return true;
    }

    private static uint Char<T>(T c)
        where T : unmanaged, IBinaryInteger<T> => uint.CreateTruncating(c);

    private static bool IsDigit(uint c) => c - '0' <= 9;

    private static bool Expect<T>(ReadOnlySpan<T> s, ref int i, char c)
        where T : unmanaged, IBinaryInteger<T>
    {
        if (i < s.Length && Char(s[i]) == c)
        {
            i++;
            return true;
        }

        return false;
    }

    private static bool ReadTwo<T>(ReadOnlySpan<T> s, ref int i, out int value)
        where T : unmanaged, IBinaryInteger<T>
    {
        value = 0;
        if (i + 2 > s.Length)
        {
            return false;
        }

        var a = Char(s[i]);
        var b = Char(s[i + 1]);
        if (!IsDigit(a) || !IsDigit(b))
        {
            return false;
        }

        value = (int)(((a - '0') * 10) + (b - '0'));
        i += 2;
        return true;
    }
}
