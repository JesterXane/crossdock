using System.Diagnostics.CodeAnalysis;
using System.Numerics;

namespace Crossdock.Infrastructure.Types;

/// <summary>
/// A CrossDB <c>INTERVAL YEAR TO MONTH</c> value: a signed 32-bit number of months
/// (wiki CrossDB-Storage-Format, "Values and types (DB 23)").
/// </summary>
/// <remarks>
/// <para>The canonical text is <c>[-]Y-M</c>: an optional minus sign, the whole years without leading zeros, a hyphen and the
/// remaining months 0 to 11. This is the SQL standard's year-month interval form, as PostgreSQL documents it: <c>1-2</c> is
/// "SQL standard format: 1 year 2 months" (<see href="https://www.postgresql.org/docs/current/datatype-datetime.html#DATATYPE-INTERVAL-INPUT"/>,
/// "Interval Input"). Both parts share the sign: −14 months is <c>-1-2</c>.</para>
/// <para>Arithmetic is checked: a result outside <see cref="int"/> throws <see cref="OverflowException"/>.</para>
/// <para>Formatting and parsing are invariant: any <see cref="IFormatProvider"/> is ignored, and the only format accepted is
/// null or empty; any other format string throws <see cref="FormatException"/>.</para>
/// </remarks>
public readonly struct IntervalYearToMonth :
    IEquatable<IntervalYearToMonth>,
    IComparable<IntervalYearToMonth>,
    IComparable,
    IComparisonOperators<IntervalYearToMonth, IntervalYearToMonth, bool>,
    IAdditionOperators<IntervalYearToMonth, IntervalYearToMonth, IntervalYearToMonth>,
    ISubtractionOperators<IntervalYearToMonth, IntervalYearToMonth, IntervalYearToMonth>,
    IUnaryNegationOperators<IntervalYearToMonth, IntervalYearToMonth>,
    IMultiplyOperators<IntervalYearToMonth, int, IntervalYearToMonth>,
    ISpanFormattable,
    IUtf8SpanFormattable,
    ISpanParsable<IntervalYearToMonth>,
    IUtf8SpanParsable<IntervalYearToMonth>
{
    /// <summary>The longest canonical text, 13 characters, for example <c>-178956969-11</c>.</summary>
    public const int MaxTextLength = 13;

    private readonly int _months;

    /// <summary>Creates an interval of <paramref name="totalMonths"/> months.</summary>
    public IntervalYearToMonth(int totalMonths) => _months = totalMonths;

    /// <summary>Creates an interval of <paramref name="years"/> years and <paramref name="months"/> months
    /// (total = years × 12 + months; the two may have different signs).</summary>
    /// <exception cref="OverflowException">The total is outside <see cref="int"/>.</exception>
    public IntervalYearToMonth(int years, int months) => _months = checked((years * 12) + months);

    /// <summary>The zero interval, <c>0-0</c>.</summary>
    public static IntervalYearToMonth Zero => default;

    /// <summary>The smallest interval, <see cref="int.MinValue"/> months.</summary>
    public static IntervalYearToMonth MinValue => new(int.MinValue);

    /// <summary>The largest interval, <see cref="int.MaxValue"/> months.</summary>
    public static IntervalYearToMonth MaxValue => new(int.MaxValue);

    /// <summary>The total number of months.</summary>
    public int TotalMonths => _months;

    /// <summary>The whole years, truncated toward zero, with the interval's sign (−14 months gives −1).</summary>
    public int Years => _months / 12;

    /// <summary>The months after the whole years, −11 to 11, with the interval's sign (−14 months gives −2).</summary>
    public int Months => _months % 12;

    /// <inheritdoc/>
    public bool Equals(IntervalYearToMonth other) => _months == other._months;

    /// <inheritdoc/>
    public override bool Equals([NotNullWhen(true)] object? obj) => obj is IntervalYearToMonth other && Equals(other);

    /// <inheritdoc/>
    public override int GetHashCode() => _months.GetHashCode();

    /// <summary>Compares by number of months.</summary>
    public int CompareTo(IntervalYearToMonth other) => _months.CompareTo(other._months);

    /// <inheritdoc/>
    public int CompareTo(object? obj) => obj switch
    {
        null => 1,
        IntervalYearToMonth other => CompareTo(other),
        _ => throw new ArgumentException($"Object must be of type {nameof(IntervalYearToMonth)}.", nameof(obj)),
    };

    /// <summary>Equal number of months.</summary>
    public static bool operator ==(IntervalYearToMonth left, IntervalYearToMonth right) => left._months == right._months;

    /// <summary>Different number of months.</summary>
    public static bool operator !=(IntervalYearToMonth left, IntervalYearToMonth right) => left._months != right._months;

    /// <summary>Compares by number of months.</summary>
    public static bool operator <(IntervalYearToMonth left, IntervalYearToMonth right) => left._months < right._months;

    /// <summary>Compares by number of months.</summary>
    public static bool operator >(IntervalYearToMonth left, IntervalYearToMonth right) => left._months > right._months;

    /// <summary>Compares by number of months.</summary>
    public static bool operator <=(IntervalYearToMonth left, IntervalYearToMonth right) => left._months <= right._months;

    /// <summary>Compares by number of months.</summary>
    public static bool operator >=(IntervalYearToMonth left, IntervalYearToMonth right) => left._months >= right._months;

    /// <summary>The sum. Checked.</summary>
    /// <exception cref="OverflowException">The result is outside <see cref="int"/> months.</exception>
    public static IntervalYearToMonth operator +(IntervalYearToMonth left, IntervalYearToMonth right) => new(checked(left._months + right._months));

    /// <summary>The difference. Checked.</summary>
    /// <exception cref="OverflowException">The result is outside <see cref="int"/> months.</exception>
    public static IntervalYearToMonth operator -(IntervalYearToMonth left, IntervalYearToMonth right) => new(checked(left._months - right._months));

    /// <summary>The negation. Checked.</summary>
    /// <exception cref="OverflowException">The value is <see cref="MinValue"/>.</exception>
    public static IntervalYearToMonth operator -(IntervalYearToMonth value) => new(checked(-value._months));

    /// <summary>The product with a whole number. Checked.</summary>
    /// <exception cref="OverflowException">The result is outside <see cref="int"/> months.</exception>
    public static IntervalYearToMonth operator *(IntervalYearToMonth left, int right) => new(checked(left._months * right));

    /// <summary>The product with a whole number. Checked.</summary>
    /// <exception cref="OverflowException">The result is outside <see cref="int"/> months.</exception>
    public static IntervalYearToMonth operator *(int left, IntervalYearToMonth right) => new(checked(left * right._months));

    /// <summary>The canonical text, <c>[-]Y-M</c>.</summary>
    public override string ToString()
    {
        Span<char> buffer = stackalloc char[MaxTextLength];
        var written = Write(buffer);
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

        charsWritten = Write(destination);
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

        bytesWritten = Write(utf8Destination);
        return true;
    }

    private static void CheckFormat(ReadOnlySpan<char> format)
    {
        if (!format.IsEmpty)
        {
            throw new FormatException("IntervalYearToMonth has only its canonical text format; pass a null or empty format.");
        }
    }

    private static int DigitCount(long value)
    {
        var digits = 1;
        while (value >= 10)
        {
            value /= 10;
            digits++;
        }

        return digits;
    }

    private int Length()
    {
        var magnitude = Math.Abs((long)_months);
        var years = magnitude / 12;
        var months = magnitude % 12;
        return (_months < 0 ? 1 : 0) + DigitCount(years) + 1 + DigitCount(months);
    }

    private int Write<T>(Span<T> destination)
        where T : unmanaged, IBinaryInteger<T>
    {
        var magnitude = Math.Abs((long)_months);
        var i = 0;
        if (_months < 0)
        {
            destination[i++] = T.CreateTruncating((uint)'-');
        }

        i += WriteDigits(destination[i..], magnitude / 12);
        destination[i++] = T.CreateTruncating((uint)'-');
        i += WriteDigits(destination[i..], magnitude % 12);
        return i;
    }

    private static int WriteDigits<T>(Span<T> destination, long value)
        where T : unmanaged, IBinaryInteger<T>
    {
        var digits = DigitCount(value);
        for (var d = digits - 1; d >= 0; d--)
        {
            destination[d] = T.CreateTruncating((uint)('0' + (value % 10)));
            value /= 10;
        }

        return digits;
    }

    /// <summary>
    /// Parses the canonical text <c>[-]Y-M</c> only: years without leading zeros (a single <c>0</c> allowed), months 0 to
    /// 11 without leading zeros, no <c>+</c>, no whitespace, and no <c>-</c> on zero (<c>-0-0</c> is rejected).
    /// Allocation-free.
    /// </summary>
    /// <exception cref="FormatException">The text is not in that form.</exception>
    /// <exception cref="OverflowException">The value is outside <see cref="int"/> months.</exception>
    public static IntervalYearToMonth Parse(ReadOnlySpan<char> s) => ParseOrThrow(s);

    /// <inheritdoc cref="Parse(ReadOnlySpan{char})"/>
    public static IntervalYearToMonth Parse(ReadOnlySpan<byte> utf8Text) => ParseOrThrow(utf8Text);

    /// <inheritdoc cref="Parse(ReadOnlySpan{char})"/>
    /// <exception cref="ArgumentNullException"><paramref name="s"/> is null.</exception>
    public static IntervalYearToMonth Parse(string s)
    {
        ArgumentNullException.ThrowIfNull(s);
        return ParseOrThrow(s.AsSpan());
    }

    /// <inheritdoc cref="Parse(string)"/>
    public static IntervalYearToMonth Parse(string s, IFormatProvider? provider) => Parse(s);

    /// <inheritdoc cref="Parse(ReadOnlySpan{char})"/>
    public static IntervalYearToMonth Parse(ReadOnlySpan<char> s, IFormatProvider? provider) => ParseOrThrow(s);

    /// <inheritdoc cref="Parse(ReadOnlySpan{char})"/>
    public static IntervalYearToMonth Parse(ReadOnlySpan<byte> utf8Text, IFormatProvider? provider) => ParseOrThrow(utf8Text);

    /// <summary>Tries to parse; returns false for invalid or out-of-range text.</summary>
    public static bool TryParse(ReadOnlySpan<char> s, out IntervalYearToMonth result) => TryParseCore(s, out result) == ParseStatus.Ok;

    /// <summary>Tries to parse UTF-8 text; returns false for invalid or out-of-range text.</summary>
    public static bool TryParse(ReadOnlySpan<byte> utf8Text, out IntervalYearToMonth result) => TryParseCore(utf8Text, out result) == ParseStatus.Ok;

    /// <summary>Tries to parse; returns false for null, invalid or out-of-range text.</summary>
    public static bool TryParse([NotNullWhen(true)] string? s, out IntervalYearToMonth result)
    {
        if (s is null)
        {
            result = default;
            return false;
        }

        return TryParse(s.AsSpan(), out result);
    }

    /// <inheritdoc cref="TryParse(string, out IntervalYearToMonth)"/>
    public static bool TryParse([NotNullWhen(true)] string? s, IFormatProvider? provider, out IntervalYearToMonth result) => TryParse(s, out result);

    /// <inheritdoc cref="TryParse(ReadOnlySpan{char}, out IntervalYearToMonth)"/>
    public static bool TryParse(ReadOnlySpan<char> s, IFormatProvider? provider, out IntervalYearToMonth result) => TryParse(s, out result);

    /// <inheritdoc cref="TryParse(ReadOnlySpan{byte}, out IntervalYearToMonth)"/>
    public static bool TryParse(ReadOnlySpan<byte> utf8Text, IFormatProvider? provider, out IntervalYearToMonth result) => TryParse(utf8Text, out result);

    private enum ParseStatus
    {
        Ok,
        Format,
        Overflow,
    }

    private static IntervalYearToMonth ParseOrThrow<T>(ReadOnlySpan<T> s)
        where T : unmanaged, IBinaryInteger<T> => TryParseCore(s, out var result) switch
        {
            ParseStatus.Ok => result,
            ParseStatus.Overflow => throw new OverflowException("The interval is outside the INTERVAL YEAR TO MONTH range (a signed 32-bit number of months)."),
            _ => throw new FormatException("Not a valid INTERVAL YEAR TO MONTH text."),
        };

    private static ParseStatus TryParseCore<T>(ReadOnlySpan<T> s, out IntervalYearToMonth result)
        where T : unmanaged, IBinaryInteger<T>
    {
        result = default;
        var i = 0;
        var negative = false;
        if (i < s.Length && uint.CreateTruncating(s[i]) == '-')
        {
            negative = true;
            i++;
        }

        if (!ReadNumber(s, ref i, out var years))
        {
            return ParseStatus.Format;
        }

        if (i >= s.Length || uint.CreateTruncating(s[i]) != '-')
        {
            return ParseStatus.Format;
        }

        i++;
        if (!ReadNumber(s, ref i, out var months) || months > 11 || i != s.Length)
        {
            return ParseStatus.Format;
        }

        if (years == long.MaxValue)
        {
            return ParseStatus.Overflow;
        }

        var total = (years * 12) + months;
        if (negative)
        {
            if (total == 0)
            {
                return ParseStatus.Format;
            }

            total = -total;
        }

        if (total < int.MinValue || total > int.MaxValue)
        {
            return ParseStatus.Overflow;
        }

        result = new IntervalYearToMonth((int)total);
        return ParseStatus.Ok;
    }

    /// <summary>Reads digits with no leading zero; a value past 2^31 years is clamped to <see cref="long.MaxValue"/> (overflow).</summary>
    private static bool ReadNumber<T>(ReadOnlySpan<T> s, ref int i, out long value)
        where T : unmanaged, IBinaryInteger<T>
    {
        value = 0;
        var start = i;
        while (i < s.Length && uint.CreateTruncating(s[i]) - '0' <= 9)
        {
            if (value != long.MaxValue)
            {
                value = (value * 10) + (uint.CreateTruncating(s[i]) - '0');
                if (value > (long)int.MaxValue + 1)
                {
                    value = long.MaxValue;
                }
            }

            i++;
        }

        var count = i - start;
        if (count == 0)
        {
            return false;
        }

        return count == 1 || uint.CreateTruncating(s[start]) != '0';
    }
}
