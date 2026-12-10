using System.Buffers.Binary;
using System.Diagnostics.CodeAnalysis;
using System.Globalization;
using System.Numerics;
using System.Runtime.InteropServices;

namespace Crossdock.Infrastructure.Types;

/// <summary>
/// A 256-bit two's-complement signed integer: CrossDB's <c>INT256</c> (wiki CrossDB-Storage-Format, "Values and types (DB 23)").
/// Its range is −2^255 to 2^255 − 1. It follows the shape of .NET's <see cref="Int128"/>
/// (https://learn.microsoft.com/en-us/dotnet/api/system.int128) and implements .NET generic math through
/// <see cref="IBinaryInteger{TSelf}"/> (https://learn.microsoft.com/en-us/dotnet/api/system.numerics.ibinaryinteger-1)
/// and <see cref="ISignedNumber{TSelf}"/>.
/// </summary>
/// <remarks>
/// <para>The value is held as the two <see cref="UInt128"/> halves of its two's-complement bit pattern; the 32-byte little-endian form
/// is the lower half's 16 bytes, little-endian, then the upper half's.</para>
/// <para>Unchecked operators wrap modulo 2^256, like <see cref="Int128"/>'s; the <c>checked</c> operators throw
/// <see cref="OverflowException"/>. Division by zero throws <see cref="DivideByZeroException"/>, and <see cref="MinValue"/> / −1 and
/// <see cref="MinValue"/> % −1 throw <see cref="OverflowException"/> even unchecked, as <see cref="Int128"/>'s operators do in .NET 10.</para>
/// <para>Text: the canonical text of the spec ("Canonical text": decimal, <c>-</c> for negatives, no leading zeros). Formatting accepts
/// only a null or empty format string (any other throws <see cref="FormatException"/>). The <see cref="IFormatProvider"/> is ignored and
/// the text is always invariant. <see cref="NumberStyles"/> arguments are ignored: parsing always accepts exactly the canonical grammar,
/// so it rejects white space, <c>+</c>, leading zeros (except a lone <c>0</c>), <c>-0</c> and an empty input with
/// <see cref="FormatException"/>, and a well-formed value out of range with <see cref="OverflowException"/>.</para>
/// </remarks>
[StructLayout(LayoutKind.Sequential)]
public readonly struct Int256
    : IBinaryInteger<Int256>,
      ISignedNumber<Int256>,
      IMinMaxValue<Int256>
{
    private const int Size = 32;

    private readonly UInt128 _lower;
    private readonly UInt128 _upper;

    /// <summary>Creates a value from the upper and lower 128 bits of its two's-complement bit pattern.</summary>
    public Int256(UInt128 upper, UInt128 lower)
    {
        _lower = lower;
        _upper = upper;
    }

    private static readonly UInt256 SignBit = UInt256.One << 255;
    private static readonly double TwoPow255 = Math.ScaleB(1.0, 255);

    private UInt256 Pattern => new(_upper, _lower);

    private static Int256 FromPattern(UInt256 pattern) => new(pattern.Upper, pattern.Lower);

    private static UInt256 Magnitude(Int256 value) => IsNegative(value) ? -value.Pattern : value.Pattern;

    private static Int256 FromSignAndMagnitude(bool negative, UInt256 magnitude) => FromPattern(negative ? -magnitude : magnitude);

    private bool FitsInInt128 => _upper == (Int128.IsNegative((Int128)_lower) ? UInt128.MaxValue : UInt128.Zero);

    // ---------------------------------------------------------------- constants

    /// <summary>0.</summary>
    public static Int256 Zero => default;

    /// <summary>1.</summary>
    public static Int256 One => new(0, 1);

    /// <summary>−1.</summary>
    public static Int256 NegativeOne => new(UInt128.MaxValue, UInt128.MaxValue);

    /// <summary>The smallest value, −2^255.</summary>
    public static Int256 MinValue => new(UInt128.One << 127, 0);

    /// <summary>The largest value, 2^255 − 1.</summary>
    public static Int256 MaxValue => new(UInt128.MaxValue >> 1, UInt128.MaxValue);

    static Int256 IBinaryNumber<Int256>.AllBitsSet => NegativeOne;

    static Int256 IAdditiveIdentity<Int256, Int256>.AdditiveIdentity => Zero;

    static Int256 IMultiplicativeIdentity<Int256, Int256>.MultiplicativeIdentity => One;

    static int INumberBase<Int256>.Radix => 2;

    // ---------------------------------------------------------------- arithmetic operators

    /// <summary>Adds, wrapping modulo 2^256.</summary>
    public static Int256 operator +(Int256 left, Int256 right) => FromPattern(left.Pattern + right.Pattern);

    /// <summary>Adds; throws <see cref="OverflowException"/> if the sum is out of range.</summary>
    public static Int256 operator checked +(Int256 left, Int256 right)
    {
        Int256 sum = left + right;
        bool overflow = IsNegative(left) == IsNegative(right) && IsNegative(sum) != IsNegative(left);
        return overflow ? throw new OverflowException() : sum;
    }

    /// <summary>Subtracts, wrapping modulo 2^256.</summary>
    public static Int256 operator -(Int256 left, Int256 right) => FromPattern(left.Pattern - right.Pattern);

    /// <summary>Subtracts; throws <see cref="OverflowException"/> if the difference is out of range.</summary>
    public static Int256 operator checked -(Int256 left, Int256 right)
    {
        Int256 difference = left - right;
        bool overflow = IsNegative(left) != IsNegative(right) && IsNegative(difference) != IsNegative(left);
        return overflow ? throw new OverflowException() : difference;
    }

    /// <summary>Multiplies, wrapping modulo 2^256.</summary>
    public static Int256 operator *(Int256 left, Int256 right) => FromPattern(left.Pattern * right.Pattern);

    /// <summary>Multiplies; throws <see cref="OverflowException"/> if the product is out of range.</summary>
    public static Int256 operator checked *(Int256 left, Int256 right)
    {
        bool negative = IsNegative(left) != IsNegative(right);
        UInt256.MultiplyFull(Magnitude(left), Magnitude(right), out UInt256 high, out UInt256 low);
        if (high != UInt256.Zero || low > SignBit || (low == SignBit && !negative))
        {
            throw new OverflowException();
        }

        return FromSignAndMagnitude(negative, low);
    }

    /// <summary>
    /// Divides, truncating toward zero. Throws <see cref="DivideByZeroException"/> for a zero divisor and <see cref="OverflowException"/>
    /// for <see cref="MinValue"/> / −1, as <see cref="Int128"/>'s division does.
    /// </summary>
    public static Int256 operator /(Int256 left, Int256 right)
    {
        Int256 quotient = DivRemCore(left, right, out _);
        return quotient;
    }

    /// <summary>
    /// The remainder of truncating division; it has the dividend's sign. Throws <see cref="DivideByZeroException"/> for a zero divisor and
    /// <see cref="OverflowException"/> for <see cref="MinValue"/> % −1, as <see cref="Int128"/>'s remainder does.
    /// </summary>
    public static Int256 operator %(Int256 left, Int256 right)
    {
        DivRemCore(left, right, out Int256 remainder);
        return remainder;
    }

    private static Int256 DivRemCore(Int256 left, Int256 right, out Int256 remainder)
    {
        if (right == Zero)
        {
            throw new DivideByZeroException();
        }

        if (left == MinValue && right == NegativeOne)
        {
            throw new OverflowException();
        }

        bool leftNegative = IsNegative(left);
        UInt256 quotient = UInt256.DivRemCore(Magnitude(left), Magnitude(right), out UInt256 rem);
        remainder = FromSignAndMagnitude(leftNegative, rem);
        return FromSignAndMagnitude(leftNegative != IsNegative(right), quotient);
    }

    /// <summary>Adds one, wrapping from <see cref="MaxValue"/> to <see cref="MinValue"/>.</summary>
    public static Int256 operator ++(Int256 value) => value + One;

    /// <summary>Adds one; throws <see cref="OverflowException"/> at <see cref="MaxValue"/>.</summary>
    public static Int256 operator checked ++(Int256 value) => checked(value + One);

    /// <summary>Subtracts one, wrapping from <see cref="MinValue"/> to <see cref="MaxValue"/>.</summary>
    public static Int256 operator --(Int256 value) => value - One;

    /// <summary>Subtracts one; throws <see cref="OverflowException"/> at <see cref="MinValue"/>.</summary>
    public static Int256 operator checked --(Int256 value) => checked(value - One);

    /// <summary>Negates, wrapping: −<see cref="MinValue"/> is <see cref="MinValue"/>, as for <see cref="Int128"/>.</summary>
    public static Int256 operator -(Int256 value) => FromPattern(-value.Pattern);

    /// <summary>Negates; throws <see cref="OverflowException"/> for <see cref="MinValue"/>.</summary>
    public static Int256 operator checked -(Int256 value) => value == MinValue ? throw new OverflowException() : -value;

    /// <summary>Returns the value.</summary>
    public static Int256 operator +(Int256 value) => value;

    // ---------------------------------------------------------------- bitwise and shift operators

    /// <summary>Bitwise AND.</summary>
    public static Int256 operator &(Int256 left, Int256 right) => new(left._upper & right._upper, left._lower & right._lower);

    /// <summary>Bitwise OR.</summary>
    public static Int256 operator |(Int256 left, Int256 right) => new(left._upper | right._upper, left._lower | right._lower);

    /// <summary>Bitwise exclusive OR.</summary>
    public static Int256 operator ^(Int256 left, Int256 right) => new(left._upper ^ right._upper, left._lower ^ right._lower);

    /// <summary>Bitwise complement.</summary>
    public static Int256 operator ~(Int256 value) => new(~value._upper, ~value._lower);

    /// <summary>Shifts left by <paramref name="shiftAmount"/> &amp; 255 bits, as .NET masks shift counts to the type's width.</summary>
    public static Int256 operator <<(Int256 value, int shiftAmount) => FromPattern(value.Pattern << shiftAmount);

    /// <summary>Shifts right arithmetically (copying the sign bit) by <paramref name="shiftAmount"/> &amp; 255 bits.</summary>
    public static Int256 operator >>(Int256 value, int shiftAmount)
    {
        int s = shiftAmount & 255;
        if (s == 0)
        {
            return value;
        }

        Int128 upper = (Int128)value._upper;
        if (s >= 128)
        {
            return new Int256((UInt128)(upper >> 127), (UInt128)(upper >> (s - 128)));
        }

        return new Int256((UInt128)(upper >> s), (value._lower >> s) | (value._upper << (128 - s)));
    }

    /// <summary>Shifts right logically (filling with zeros) by <paramref name="shiftAmount"/> &amp; 255 bits.</summary>
    public static Int256 operator >>>(Int256 value, int shiftAmount) => FromPattern(value.Pattern >> shiftAmount);

    // ---------------------------------------------------------------- comparison

    /// <inheritdoc/>
    public static bool operator ==(Int256 left, Int256 right) => left._lower == right._lower && left._upper == right._upper;

    /// <inheritdoc/>
    public static bool operator !=(Int256 left, Int256 right) => !(left == right);

    /// <inheritdoc/>
    public static bool operator <(Int256 left, Int256 right) =>
        (Int128)left._upper < (Int128)right._upper || (left._upper == right._upper && left._lower < right._lower);

    /// <inheritdoc/>
    public static bool operator >(Int256 left, Int256 right) => right < left;

    /// <inheritdoc/>
    public static bool operator <=(Int256 left, Int256 right) => !(right < left);

    /// <inheritdoc/>
    public static bool operator >=(Int256 left, Int256 right) => !(left < right);

    /// <inheritdoc/>
    public int CompareTo(Int256 other) => this < other ? -1 : this > other ? 1 : 0;

    /// <summary>Compares with another <see cref="Int256"/>; null sorts first; any other type throws <see cref="ArgumentException"/>.</summary>
    public int CompareTo(object? obj) => obj switch
    {
        null => 1,
        Int256 other => CompareTo(other),
        _ => throw new ArgumentException("The object is not an Int256.", nameof(obj)),
    };

    /// <inheritdoc/>
    public bool Equals(Int256 other) => this == other;

    /// <inheritdoc/>
    public override bool Equals([NotNullWhen(true)] object? obj) => obj is Int256 other && this == other;

    /// <inheritdoc/>
    public override int GetHashCode() => HashCode.Combine(_lower, _upper);

    // ---------------------------------------------------------------- number functions

    /// <summary>Quotient and remainder, as <c>/</c> and <c>%</c>.</summary>
    public static (Int256 Quotient, Int256 Remainder) DivRem(Int256 left, Int256 right)
    {
        Int256 quotient = DivRemCore(left, right, out Int256 remainder);
        return (quotient, remainder);
    }

    /// <summary>The number of leading zero bits of the bit pattern (0 for a negative value, 256 for 0).</summary>
    public static Int256 LeadingZeroCount(Int256 value) => UInt256.LeadingZeroCountInt(value.Pattern);

    /// <summary>The number of trailing zero bits (256 for 0).</summary>
    public static Int256 TrailingZeroCount(Int256 value) => UInt256.TrailingZeroCountInt(value.Pattern);

    /// <summary>The number of set bits of the bit pattern.</summary>
    public static Int256 PopCount(Int256 value) => (int)(UInt128.PopCount(value._lower) + UInt128.PopCount(value._upper));

    /// <summary>Rotates the bit pattern left by <paramref name="rotateAmount"/> &amp; 255 bits.</summary>
    public static Int256 RotateLeft(Int256 value, int rotateAmount) => FromPattern(UInt256.RotateLeft(value.Pattern, rotateAmount));

    /// <summary>Rotates the bit pattern right by <paramref name="rotateAmount"/> &amp; 255 bits.</summary>
    public static Int256 RotateRight(Int256 value, int rotateAmount) => FromPattern(UInt256.RotateRight(value.Pattern, rotateAmount));

    /// <summary>True when the value is a positive power of two.</summary>
    public static bool IsPow2(Int256 value) => !IsNegative(value) && UInt256.IsPow2(value.Pattern);

    /// <summary>
    /// The base-2 logarithm, rounded down; 0 for 0. Throws <see cref="ArgumentOutOfRangeException"/> for a negative value, as
    /// <see cref="Int128.Log2(Int128)"/> does.
    /// </summary>
    public static Int256 Log2(Int256 value)
    {
        if (IsNegative(value))
        {
            throw new ArgumentOutOfRangeException(nameof(value), "The value must not be negative.");
        }

        return (int)(255 - UInt256.LeadingZeroCountInt(value.Pattern | UInt256.One));
    }

    /// <summary>The absolute value; throws <see cref="OverflowException"/> for <see cref="MinValue"/>, as <see cref="Int128.Abs(Int128)"/> does.</summary>
    public static Int256 Abs(Int256 value)
    {
        if (!IsNegative(value))
        {
            return value;
        }

        return value == MinValue ? throw new OverflowException("Negating the minimum value of a twos complement number is invalid.") : -value;
    }

    /// <summary>Clamps to [<paramref name="min"/>, <paramref name="max"/>]; throws <see cref="ArgumentException"/> if min &gt; max.</summary>
    public static Int256 Clamp(Int256 value, Int256 min, Int256 max)
    {
        if (min > max)
        {
            throw new ArgumentException("min is greater than max.", nameof(min));
        }

        return value < min ? min : value > max ? max : value;
    }

    /// <summary>
    /// The magnitude of <paramref name="value"/> with the sign of <paramref name="sign"/> (0 counts as positive). Throws
    /// <see cref="OverflowException"/> when the result would be +2^255, as <see cref="Int128.CopySign(Int128, Int128)"/> does.
    /// </summary>
    public static Int256 CopySign(Int256 value, Int256 sign)
    {
        Int256 absolute = IsNegative(value) ? -value : value;
        if (!IsNegative(sign))
        {
            return IsNegative(absolute) ? throw new OverflowException() : absolute;
        }

        return -absolute;
    }

    /// <summary>The larger of two values.</summary>
    public static Int256 Max(Int256 x, Int256 y) => x >= y ? x : y;

    /// <summary>The smaller of two values.</summary>
    public static Int256 Min(Int256 x, Int256 y) => x <= y ? x : y;

    /// <summary>
    /// The value with the larger magnitude; on equal magnitudes, the positive one. <see cref="MinValue"/> has the largest magnitude.
    /// Same rule as <see cref="Int128.MaxMagnitude(Int128, Int128)"/>.
    /// </summary>
    public static Int256 MaxMagnitude(Int256 x, Int256 y)
    {
        int c = Magnitude(x).CompareTo(Magnitude(y));
        return c > 0 ? x : c < 0 ? y : IsNegative(x) ? y : x;
    }

    /// <summary>
    /// The value with the smaller magnitude; on equal magnitudes, the negative one. Same rule as
    /// <see cref="Int128.MinMagnitude(Int128, Int128)"/>.
    /// </summary>
    public static Int256 MinMagnitude(Int256 x, Int256 y)
    {
        int c = Magnitude(x).CompareTo(Magnitude(y));
        return c < 0 ? x : c > 0 ? y : IsNegative(x) ? x : y;
    }

    /// <summary>−1, 0 or 1.</summary>
    public static int Sign(Int256 value) => IsNegative(value) ? -1 : value == Zero ? 0 : 1;

    /// <summary>True when the value is below 0.</summary>
    public static bool IsNegative(Int256 value) => Int128.IsNegative((Int128)value._upper);

    /// <summary>True when the value is 0 or above, as <see cref="Int128.IsPositive(Int128)"/> treats 0.</summary>
    public static bool IsPositive(Int256 value) => !IsNegative(value);

    /// <summary>True when the value is even.</summary>
    public static bool IsEvenInteger(Int256 value) => ((ulong)value._lower & 1) == 0;

    /// <summary>True when the value is odd.</summary>
    public static bool IsOddInteger(Int256 value) => ((ulong)value._lower & 1) != 0;

    static Int256 INumber<Int256>.MaxNumber(Int256 x, Int256 y) => Max(x, y);

    static Int256 INumber<Int256>.MinNumber(Int256 x, Int256 y) => Min(x, y);

    static Int256 INumberBase<Int256>.MaxMagnitudeNumber(Int256 x, Int256 y) => MaxMagnitude(x, y);

    static Int256 INumberBase<Int256>.MinMagnitudeNumber(Int256 x, Int256 y) => MinMagnitude(x, y);

    static bool INumberBase<Int256>.IsCanonical(Int256 value) => true;

    static bool INumberBase<Int256>.IsComplexNumber(Int256 value) => false;

    static bool INumberBase<Int256>.IsFinite(Int256 value) => true;

    static bool INumberBase<Int256>.IsImaginaryNumber(Int256 value) => false;

    static bool INumberBase<Int256>.IsInfinity(Int256 value) => false;

    static bool INumberBase<Int256>.IsInteger(Int256 value) => true;

    static bool INumberBase<Int256>.IsNaN(Int256 value) => false;

    static bool INumberBase<Int256>.IsNegativeInfinity(Int256 value) => false;

    static bool INumberBase<Int256>.IsNormal(Int256 value) => value != Zero;

    static bool INumberBase<Int256>.IsPositiveInfinity(Int256 value) => false;

    static bool INumberBase<Int256>.IsRealNumber(Int256 value) => true;

    static bool INumberBase<Int256>.IsSubnormal(Int256 value) => false;

    static bool INumberBase<Int256>.IsZero(Int256 value) => value == Zero;

    // ---------------------------------------------------------------- bytes

    int IBinaryInteger<Int256>.GetByteCount() => Size;

    int IBinaryInteger<Int256>.GetShortestBitLength() => IsNegative(this)
        ? 257 - UInt256.LeadingZeroCountInt(~Pattern)
        : 256 - UInt256.LeadingZeroCountInt(Pattern);

    bool IBinaryInteger<Int256>.TryWriteBigEndian(Span<byte> destination, out int bytesWritten)
    {
        if (destination.Length < Size)
        {
            bytesWritten = 0;
            return false;
        }

        BinaryPrimitives.WriteUInt128BigEndian(destination, _upper);
        BinaryPrimitives.WriteUInt128BigEndian(destination[16..], _lower);
        bytesWritten = Size;
        return true;
    }

    bool IBinaryInteger<Int256>.TryWriteLittleEndian(Span<byte> destination, out int bytesWritten)
    {
        if (destination.Length < Size)
        {
            bytesWritten = 0;
            return false;
        }

        BinaryPrimitives.WriteUInt128LittleEndian(destination, _lower);
        BinaryPrimitives.WriteUInt128LittleEndian(destination[16..], _upper);
        bytesWritten = Size;
        return true;
    }

    static bool IBinaryInteger<Int256>.TryReadBigEndian(ReadOnlySpan<byte> source, bool isUnsigned, out Int256 value) =>
        TryReadBytes(source, isUnsigned, bigEndian: true, out value);

    static bool IBinaryInteger<Int256>.TryReadLittleEndian(ReadOnlySpan<byte> source, bool isUnsigned, out Int256 value) =>
        TryReadBytes(source, isUnsigned, bigEndian: false, out value);

    private static bool TryReadBytes(ReadOnlySpan<byte> source, bool isUnsigned, bool bigEndian, out Int256 value)
    {
        // The value read fits when its 256-bit pattern's sign bit agrees with the value's sign.
        if (!UInt256.TryReadPattern(source, isUnsigned, bigEndian, out UInt256 pattern, out bool negative)
            || ((pattern & SignBit) != UInt256.Zero) != negative)
        {
            value = Zero;
            return false;
        }

        value = FromPattern(pattern);
        return true;
    }

    // ---------------------------------------------------------------- formatting

    /// <summary>The canonical text: <c>-</c> for a negative value, then decimal digits with no leading zeros.</summary>
    public override string ToString()
    {
        Span<char> buffer = stackalloc char[UInt256.MaxDigits + 1];
        UInt256.TryFormatMagnitude(Magnitude(this), IsNegative(this), buffer, out int written);
        return new string(buffer[..written]);
    }

    /// <summary>The canonical text. <paramref name="format"/> must be null or empty; <paramref name="formatProvider"/> is ignored (always invariant).</summary>
    public string ToString(string? format, IFormatProvider? formatProvider)
    {
        UInt256.ValidateFormat(format);
        return ToString();
    }

    /// <summary>Writes the canonical text as UTF-16, allocation-free. <paramref name="format"/> must be empty; <paramref name="provider"/> is ignored.</summary>
    public bool TryFormat(Span<char> destination, out int charsWritten, ReadOnlySpan<char> format = default, IFormatProvider? provider = null)
    {
        UInt256.ValidateFormat(format);
        return UInt256.TryFormatMagnitude(Magnitude(this), IsNegative(this), destination, out charsWritten);
    }

    /// <summary>Writes the canonical text as UTF-8, allocation-free. <paramref name="format"/> must be empty; <paramref name="provider"/> is ignored.</summary>
    public bool TryFormat(Span<byte> utf8Destination, out int bytesWritten, ReadOnlySpan<char> format = default, IFormatProvider? provider = null)
    {
        UInt256.ValidateFormat(format);
        return UInt256.TryFormatMagnitude(Magnitude(this), IsNegative(this), utf8Destination, out bytesWritten);
    }

    // ---------------------------------------------------------------- parsing

    private static UInt256.ParseStatus ParseCore<TChar>(ReadOnlySpan<TChar> text, out Int256 result)
        where TChar : unmanaged, IBinaryInteger<TChar>
    {
        result = Zero;
        UInt256.ParseStatus status = UInt256.ParseMagnitude(text, out bool negative, out UInt256 magnitude);
        if (status != UInt256.ParseStatus.Success)
        {
            return status;
        }

        if (magnitude > SignBit || (magnitude == SignBit && !negative))
        {
            return UInt256.ParseStatus.Overflow;
        }

        result = FromSignAndMagnitude(negative, magnitude);
        return UInt256.ParseStatus.Success;
    }

    /// <summary>Parses canonical UTF-16 text. Throws <see cref="FormatException"/> or <see cref="OverflowException"/>.</summary>
    public static Int256 Parse(ReadOnlySpan<char> s)
    {
        UInt256.ParseStatus status = ParseCore(s, out Int256 result);
        return status == UInt256.ParseStatus.Success ? result : throw UInt256.ParseException(status);
    }

    /// <summary>Parses canonical UTF-8 text. Throws <see cref="FormatException"/> or <see cref="OverflowException"/>.</summary>
    public static Int256 Parse(ReadOnlySpan<byte> utf8Text)
    {
        UInt256.ParseStatus status = ParseCore(utf8Text, out Int256 result);
        return status == UInt256.ParseStatus.Success ? result : throw UInt256.ParseException(status);
    }

    /// <summary>Parses canonical text. Throws <see cref="ArgumentNullException"/>, <see cref="FormatException"/> or <see cref="OverflowException"/>.</summary>
    public static Int256 Parse(string s)
    {
        ArgumentNullException.ThrowIfNull(s);
        return Parse(s.AsSpan());
    }

    /// <summary>Parses canonical UTF-16 text; false for malformed or out-of-range text.</summary>
    public static bool TryParse(ReadOnlySpan<char> s, out Int256 result) => ParseCore(s, out result) == UInt256.ParseStatus.Success;

    /// <summary>Parses canonical UTF-8 text; false for malformed or out-of-range text.</summary>
    public static bool TryParse(ReadOnlySpan<byte> utf8Text, out Int256 result) => ParseCore(utf8Text, out result) == UInt256.ParseStatus.Success;

    /// <summary>Parses canonical text; false for null, malformed or out-of-range text.</summary>
    public static bool TryParse([NotNullWhen(true)] string? s, out Int256 result)
    {
        if (s is null)
        {
            result = Zero;
            return false;
        }

        return TryParse(s.AsSpan(), out result);
    }

    /// <summary>Parses canonical text; <paramref name="provider"/> is ignored.</summary>
    public static Int256 Parse(string s, IFormatProvider? provider) => Parse(s);

    /// <summary>Parses canonical text; <paramref name="style"/> and <paramref name="provider"/> are ignored.</summary>
    public static Int256 Parse(string s, NumberStyles style, IFormatProvider? provider) => Parse(s);

    /// <summary>Parses canonical text; <paramref name="provider"/> is ignored.</summary>
    public static Int256 Parse(ReadOnlySpan<char> s, IFormatProvider? provider) => Parse(s);

    /// <summary>Parses canonical text; <paramref name="style"/> and <paramref name="provider"/> are ignored.</summary>
    public static Int256 Parse(ReadOnlySpan<char> s, NumberStyles style, IFormatProvider? provider) => Parse(s);

    /// <summary>Parses canonical UTF-8 text; <paramref name="provider"/> is ignored.</summary>
    public static Int256 Parse(ReadOnlySpan<byte> utf8Text, IFormatProvider? provider) => Parse(utf8Text);

    /// <summary>Parses canonical UTF-8 text; <paramref name="style"/> and <paramref name="provider"/> are ignored.</summary>
    public static Int256 Parse(ReadOnlySpan<byte> utf8Text, NumberStyles style, IFormatProvider? provider) => Parse(utf8Text);

    /// <summary>Parses canonical text; <paramref name="provider"/> is ignored.</summary>
    public static bool TryParse([NotNullWhen(true)] string? s, IFormatProvider? provider, out Int256 result) => TryParse(s, out result);

    /// <summary>Parses canonical text; <paramref name="style"/> and <paramref name="provider"/> are ignored.</summary>
    public static bool TryParse([NotNullWhen(true)] string? s, NumberStyles style, IFormatProvider? provider, out Int256 result) => TryParse(s, out result);

    /// <summary>Parses canonical text; <paramref name="provider"/> is ignored.</summary>
    public static bool TryParse(ReadOnlySpan<char> s, IFormatProvider? provider, out Int256 result) => TryParse(s, out result);

    /// <summary>Parses canonical text; <paramref name="style"/> and <paramref name="provider"/> are ignored.</summary>
    public static bool TryParse(ReadOnlySpan<char> s, NumberStyles style, IFormatProvider? provider, out Int256 result) => TryParse(s, out result);

    /// <summary>Parses canonical UTF-8 text; <paramref name="provider"/> is ignored.</summary>
    public static bool TryParse(ReadOnlySpan<byte> utf8Text, IFormatProvider? provider, out Int256 result) => TryParse(utf8Text, out result);

    /// <summary>Parses canonical UTF-8 text; <paramref name="style"/> and <paramref name="provider"/> are ignored.</summary>
    public static bool TryParse(ReadOnlySpan<byte> utf8Text, NumberStyles style, IFormatProvider? provider, out Int256 result) => TryParse(utf8Text, out result);

    // ---------------------------------------------------------------- conversions: integers

    /// <summary>Converts losslessly.</summary>
    public static implicit operator Int256(sbyte value) => (Int128)value;

    /// <summary>Converts losslessly.</summary>
    public static implicit operator Int256(byte value) => (UInt128)value;

    /// <summary>Converts losslessly.</summary>
    public static implicit operator Int256(short value) => (Int128)value;

    /// <summary>Converts losslessly.</summary>
    public static implicit operator Int256(ushort value) => (UInt128)value;

    /// <summary>Converts losslessly.</summary>
    public static implicit operator Int256(char value) => (UInt128)value;

    /// <summary>Converts losslessly.</summary>
    public static implicit operator Int256(int value) => (Int128)value;

    /// <summary>Converts losslessly.</summary>
    public static implicit operator Int256(uint value) => (UInt128)value;

    /// <summary>Converts losslessly.</summary>
    public static implicit operator Int256(long value) => (Int128)value;

    /// <summary>Converts losslessly.</summary>
    public static implicit operator Int256(ulong value) => (UInt128)value;

    /// <summary>Converts losslessly.</summary>
    public static implicit operator Int256(nint value) => (Int128)value;

    /// <summary>Converts losslessly.</summary>
    public static implicit operator Int256(nuint value) => (UInt128)value;

    /// <summary>Converts losslessly (sign-extending).</summary>
    public static implicit operator Int256(Int128 value) => new(Int128.IsNegative(value) ? UInt128.MaxValue : 0, (UInt128)value);

    /// <summary>Converts losslessly.</summary>
    public static implicit operator Int256(UInt128 value) => new(0, value);

    /// <summary>Reinterprets the bit pattern (values of 2^255 and above become negative).</summary>
    public static explicit operator Int256(UInt256 value) => FromPattern(value);

    /// <summary>Converts; throws <see cref="OverflowException"/> for 2^255 and above.</summary>
    public static explicit operator checked Int256(UInt256 value) =>
        (value & SignBit) != UInt256.Zero ? throw new OverflowException() : FromPattern(value);

    /// <summary>Reinterprets the bit pattern (negative values become 2^256 + value).</summary>
    public static explicit operator UInt256(Int256 value) => value.Pattern;

    /// <summary>Converts; throws <see cref="OverflowException"/> for a negative value.</summary>
    public static explicit operator checked UInt256(Int256 value) => IsNegative(value) ? throw new OverflowException() : value.Pattern;

    private Int128 CheckedInt128 => FitsInInt128 ? (Int128)_lower : throw new OverflowException();

    /// <summary>Keeps the low 8 bits.</summary>
    public static explicit operator sbyte(Int256 value) => (sbyte)value._lower;

    /// <summary>Converts; throws <see cref="OverflowException"/> if out of range.</summary>
    public static explicit operator checked sbyte(Int256 value) => checked((sbyte)value.CheckedInt128);

    /// <summary>Keeps the low 8 bits.</summary>
    public static explicit operator byte(Int256 value) => (byte)value._lower;

    /// <summary>Converts; throws <see cref="OverflowException"/> if out of range.</summary>
    public static explicit operator checked byte(Int256 value) => checked((byte)value.CheckedInt128);

    /// <summary>Keeps the low 16 bits.</summary>
    public static explicit operator short(Int256 value) => (short)value._lower;

    /// <summary>Converts; throws <see cref="OverflowException"/> if out of range.</summary>
    public static explicit operator checked short(Int256 value) => checked((short)value.CheckedInt128);

    /// <summary>Keeps the low 16 bits.</summary>
    public static explicit operator ushort(Int256 value) => (ushort)value._lower;

    /// <summary>Converts; throws <see cref="OverflowException"/> if out of range.</summary>
    public static explicit operator checked ushort(Int256 value) => checked((ushort)value.CheckedInt128);

    /// <summary>Keeps the low 16 bits.</summary>
    public static explicit operator char(Int256 value) => (char)value._lower;

    /// <summary>Converts; throws <see cref="OverflowException"/> if out of range.</summary>
    public static explicit operator checked char(Int256 value) => checked((char)value.CheckedInt128);

    /// <summary>Keeps the low 32 bits.</summary>
    public static explicit operator int(Int256 value) => (int)value._lower;

    /// <summary>Converts; throws <see cref="OverflowException"/> if out of range.</summary>
    public static explicit operator checked int(Int256 value) => checked((int)value.CheckedInt128);

    /// <summary>Keeps the low 32 bits.</summary>
    public static explicit operator uint(Int256 value) => (uint)value._lower;

    /// <summary>Converts; throws <see cref="OverflowException"/> if out of range.</summary>
    public static explicit operator checked uint(Int256 value) => checked((uint)value.CheckedInt128);

    /// <summary>Keeps the low 64 bits.</summary>
    public static explicit operator long(Int256 value) => (long)value._lower;

    /// <summary>Converts; throws <see cref="OverflowException"/> if out of range.</summary>
    public static explicit operator checked long(Int256 value) => checked((long)value.CheckedInt128);

    /// <summary>Keeps the low 64 bits.</summary>
    public static explicit operator ulong(Int256 value) => (ulong)value._lower;

    /// <summary>Converts; throws <see cref="OverflowException"/> if out of range.</summary>
    public static explicit operator checked ulong(Int256 value) => checked((ulong)value.CheckedInt128);

    /// <summary>Keeps the low pointer-size bits.</summary>
    public static explicit operator nint(Int256 value) => (nint)value._lower;

    /// <summary>Converts; throws <see cref="OverflowException"/> if out of range.</summary>
    public static explicit operator checked nint(Int256 value) => checked((nint)value.CheckedInt128);

    /// <summary>Keeps the low pointer-size bits.</summary>
    public static explicit operator nuint(Int256 value) => (nuint)value._lower;

    /// <summary>Converts; throws <see cref="OverflowException"/> if out of range.</summary>
    public static explicit operator checked nuint(Int256 value) => checked((nuint)value.CheckedInt128);

    /// <summary>Keeps the low 128 bits.</summary>
    public static explicit operator Int128(Int256 value) => (Int128)value._lower;

    /// <summary>Converts; throws <see cref="OverflowException"/> if out of range.</summary>
    public static explicit operator checked Int128(Int256 value) => value.CheckedInt128;

    /// <summary>Keeps the low 128 bits.</summary>
    public static explicit operator UInt128(Int256 value) => value._lower;

    /// <summary>Converts; throws <see cref="OverflowException"/> if out of range.</summary>
    public static explicit operator checked UInt128(Int256 value) =>
        value._upper != 0 ? throw new OverflowException() : value._lower;

    /// <summary>Converts losslessly.</summary>
    public static implicit operator BigInteger(Int256 value)
    {
        Span<byte> bytes = stackalloc byte[Size];
        BinaryPrimitives.WriteUInt128LittleEndian(bytes, value._lower);
        BinaryPrimitives.WriteUInt128LittleEndian(bytes[16..], value._upper);
        return new BigInteger(bytes, isUnsigned: false, isBigEndian: false);
    }

    private static readonly BigInteger BigMin = -(BigInteger.One << 255);
    private static readonly BigInteger BigMax = (BigInteger.One << 255) - 1;

    /// <summary>Converts; throws <see cref="OverflowException"/> outside [−2^255, 2^255 − 1], as <see cref="BigInteger"/>'s own explicit conversions do.</summary>
    public static explicit operator Int256(BigInteger value)
    {
        if (value < BigMin || value > BigMax)
        {
            throw new OverflowException("The value is outside Int256's range.");
        }

        return FromPattern(UInt256.FromBigIntegerBits(value));
    }

    // ---------------------------------------------------------------- conversions: floating point and decimal

    /// <summary>
    /// Converts, truncating toward zero and saturating: NaN gives 0, values ≤ −2^255 give <see cref="MinValue"/> and values ≥ 2^255 give
    /// <see cref="MaxValue"/>, as <see cref="Int128"/>'s explicit conversion from <see cref="double"/> does in .NET 10.
    /// </summary>
    public static explicit operator Int256(double value)
    {
        if (double.IsNaN(value))
        {
            return Zero;
        }

        if (value <= -TwoPow255)
        {
            return MinValue;
        }

        return value >= TwoPow255 ? MaxValue : TruncateInRange(value);
    }

    /// <summary>Converts, truncating toward zero; throws <see cref="OverflowException"/> for NaN and values outside (−2^255 − 1, 2^255).</summary>
    public static explicit operator checked Int256(double value)
    {
        if (double.IsNaN(value) || value < -TwoPow255 || value >= TwoPow255)
        {
            throw new OverflowException("The value is outside Int256's range.");
        }

        return TruncateInRange(value);
    }

    private static Int256 TruncateInRange(double value)
    {
        UInt256.TryTruncate(value, out bool negative, out UInt256 magnitude);
        return FromSignAndMagnitude(negative, magnitude);
    }

    /// <summary>Converts as from <see cref="double"/> (the widening is exact).</summary>
    public static explicit operator Int256(float value) => (Int256)(double)value;

    /// <summary>Converts as from <see cref="double"/> (the widening is exact).</summary>
    public static explicit operator checked Int256(float value) => checked((Int256)(double)value);

    /// <summary>Converts as from <see cref="double"/> (the widening is exact).</summary>
    public static explicit operator Int256(Half value) => (Int256)(double)value;

    /// <summary>Converts as from <see cref="double"/> (the widening is exact).</summary>
    public static explicit operator checked Int256(Half value) => checked((Int256)(double)value);

    /// <summary>Converts, truncating toward zero (every <see cref="decimal"/> fits).</summary>
    public static explicit operator Int256(decimal value)
    {
        UInt256 magnitude = UInt256.FromTruncatedDecimal(value, out bool negative);
        return FromSignAndMagnitude(negative, magnitude);
    }

    /// <summary>Converts, correctly rounded to the nearest <see cref="double"/>, ties to even.</summary>
    public static explicit operator double(Int256 value)
    {
        double magnitude = UInt256.RoundToDouble(Magnitude(value), 53);
        return IsNegative(value) ? -magnitude : magnitude;
    }

    /// <summary>Converts, correctly rounded to the nearest <see cref="float"/>, ties to even.</summary>
    public static explicit operator float(Int256 value)
    {
        float magnitude = (float)UInt256.RoundToDouble(Magnitude(value), 24);
        return IsNegative(value) ? -magnitude : magnitude;
    }

    /// <summary>Converts, correctly rounded to the nearest <see cref="Half"/>, ties to even (out-of-range values give an infinity).</summary>
    public static explicit operator Half(Int256 value)
    {
        Half magnitude = (Half)UInt256.RoundToDouble(Magnitude(value), 11);
        return IsNegative(value) ? -magnitude : magnitude;
    }

    /// <summary>Converts exactly; throws <see cref="OverflowException"/> outside <see cref="decimal"/>'s range, as <see cref="Int128"/>'s conversion does.</summary>
    public static explicit operator decimal(Int256 value) => UInt256.ToDecimalMagnitude(Magnitude(value), IsNegative(value));

    // ---------------------------------------------------------------- generic conversions

    private static bool TryConvertFrom<TOther>(TOther value, UInt256.ConversionMode mode, out Int256 result)
        where TOther : INumberBase<TOther>
    {
        if (typeof(TOther) == typeof(Int256))
        {
            result = (Int256)(object)value;
            return true;
        }

        if (UInt256.IsSignedPrimitive<TOther>())
        {
            result = Int128.CreateTruncating(value);
            return true;
        }

        if (UInt256.IsUnsignedPrimitive<TOther>())
        {
            result = UInt128.CreateTruncating(value);
            return true;
        }

        if (UInt256.IsBinaryFloat<TOther>())
        {
            double d = UInt256.ToDoubleExact(value);
            result = mode == UInt256.ConversionMode.Checked ? checked((Int256)d) : (Int256)d;
            return true;
        }

        if (typeof(TOther) == typeof(decimal))
        {
            result = (Int256)(decimal)(object)value;
            return true;
        }

        if (typeof(TOther) == typeof(BigInteger))
        {
            BigInteger big = (BigInteger)(object)value;
            result = mode switch
            {
                UInt256.ConversionMode.Checked => (Int256)big,
                UInt256.ConversionMode.Saturating => big < BigMin ? MinValue : big > BigMax ? MaxValue : (Int256)big,
                _ => FromPattern(UInt256.FromBigIntegerBits(big)),
            };
            return true;
        }

        if (typeof(TOther) == typeof(UInt256))
        {
            UInt256 unsigned = (UInt256)(object)value;
            result = mode switch
            {
                UInt256.ConversionMode.Checked => checked((Int256)unsigned),
                UInt256.ConversionMode.Saturating => (unsigned & SignBit) != UInt256.Zero ? MaxValue : (Int256)unsigned,
                _ => (Int256)unsigned,
            };
            return true;
        }

        result = Zero;
        return false;
    }

    private static bool TryConvertTo<TOther>(Int256 value, UInt256.ConversionMode mode, [MaybeNullWhen(false)] out TOther result)
        where TOther : INumberBase<TOther>
    {
        if (UInt256.IsSignedPrimitive<TOther>() || UInt256.IsUnsignedPrimitive<TOther>())
        {
            bool negative = IsNegative(value);
            result = mode switch
            {
                UInt256.ConversionMode.Truncating => TOther.CreateTruncating(value._lower),
                UInt256.ConversionMode.Saturating => negative
                    ? TOther.CreateSaturating(value.FitsInInt128 ? (Int128)value._lower : Int128.MinValue)
                    : TOther.CreateSaturating(value._upper == 0 ? value._lower : UInt128.MaxValue),
                _ => negative
                    ? TOther.CreateChecked(value.CheckedInt128)
                    : value._upper == 0 ? TOther.CreateChecked(value._lower) : throw new OverflowException(),
            };
            return true;
        }

        if (typeof(TOther) == typeof(double))
        {
            result = (TOther)(object)(double)value;
            return true;
        }

        if (typeof(TOther) == typeof(float))
        {
            result = (TOther)(object)(float)value;
            return true;
        }

        if (typeof(TOther) == typeof(Half))
        {
            result = (TOther)(object)(Half)value;
            return true;
        }

        if (typeof(TOther) == typeof(decimal))
        {
            decimal d;
            if (mode == UInt256.ConversionMode.Checked)
            {
                d = (decimal)value;
            }
            else
            {
                BigInteger big = value;
                d = big > (BigInteger)decimal.MaxValue ? decimal.MaxValue
                    : big < (BigInteger)decimal.MinValue ? decimal.MinValue
                    : (decimal)value;
            }

            result = (TOther)(object)d;
            return true;
        }

        if (typeof(TOther) == typeof(BigInteger))
        {
            result = (TOther)(object)(BigInteger)value;
            return true;
        }

        if (typeof(TOther) == typeof(UInt256))
        {
            UInt256 unsigned = mode switch
            {
                UInt256.ConversionMode.Checked => checked((UInt256)value),
                UInt256.ConversionMode.Saturating => IsNegative(value) ? UInt256.Zero : (UInt256)value,
                _ => (UInt256)value,
            };
            result = (TOther)(object)unsigned;
            return true;
        }

        result = default;
        return false;
    }

    static bool INumberBase<Int256>.TryConvertFromChecked<TOther>(TOther value, out Int256 result) =>
        TryConvertFrom(value, UInt256.ConversionMode.Checked, out result);

    static bool INumberBase<Int256>.TryConvertFromSaturating<TOther>(TOther value, out Int256 result) =>
        TryConvertFrom(value, UInt256.ConversionMode.Saturating, out result);

    static bool INumberBase<Int256>.TryConvertFromTruncating<TOther>(TOther value, out Int256 result) =>
        TryConvertFrom(value, UInt256.ConversionMode.Truncating, out result);

    static bool INumberBase<Int256>.TryConvertToChecked<TOther>(Int256 value, [MaybeNullWhen(false)] out TOther result) =>
        TryConvertTo(value, UInt256.ConversionMode.Checked, out result);

    static bool INumberBase<Int256>.TryConvertToSaturating<TOther>(Int256 value, [MaybeNullWhen(false)] out TOther result) =>
        TryConvertTo(value, UInt256.ConversionMode.Saturating, out result);

    static bool INumberBase<Int256>.TryConvertToTruncating<TOther>(Int256 value, [MaybeNullWhen(false)] out TOther result) =>
        TryConvertTo(value, UInt256.ConversionMode.Truncating, out result);

    /// <summary>Converts any supported number, throwing <see cref="OverflowException"/> when it is out of range.</summary>
    public static Int256 CreateChecked<TOther>(TOther value) where TOther : INumberBase<TOther> => Create(value, UInt256.ConversionMode.Checked);

    /// <summary>Converts any supported number, clamping to [<see cref="MinValue"/>, <see cref="MaxValue"/>].</summary>
    public static Int256 CreateSaturating<TOther>(TOther value) where TOther : INumberBase<TOther> => Create(value, UInt256.ConversionMode.Saturating);

    /// <summary>Converts any supported number, keeping the low 256 bits of an integer (floating-point values saturate, as for <see cref="Int128"/>).</summary>
    public static Int256 CreateTruncating<TOther>(TOther value) where TOther : INumberBase<TOther> => Create(value, UInt256.ConversionMode.Truncating);

    private static Int256 Create<TOther>(TOther value, UInt256.ConversionMode mode) where TOther : INumberBase<TOther>
    {
        if (TryConvertFrom(value, mode, out Int256 result))
        {
            return result;
        }

        bool converted = mode switch
        {
            UInt256.ConversionMode.Checked => TOther.TryConvertToChecked(value, out result),
            UInt256.ConversionMode.Saturating => TOther.TryConvertToSaturating(value, out result),
            _ => TOther.TryConvertToTruncating(value, out result),
        };
        return converted ? result : throw new NotSupportedException($"Conversion from {typeof(TOther)} to Int256 is not supported.");
    }
}
