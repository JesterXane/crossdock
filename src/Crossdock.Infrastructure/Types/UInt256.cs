using System.Buffers.Binary;
using System.Diagnostics.CodeAnalysis;
using System.Globalization;
using System.Numerics;
using System.Runtime.InteropServices;

namespace Crossdock.Infrastructure.Types;

/// <summary>
/// A 256-bit unsigned integer: CrossDB's <c>UINT256</c> (wiki CrossDB-Storage-Format, "Values and types (DB 23)").
/// Its range is 0 to 2^256 − 1. It follows the shape of .NET's <see cref="UInt128"/>
/// (https://learn.microsoft.com/en-us/dotnet/api/system.uint128) and implements .NET generic math through
/// <see cref="IBinaryInteger{TSelf}"/> (https://learn.microsoft.com/en-us/dotnet/api/system.numerics.ibinaryinteger-1).
/// </summary>
/// <remarks>
/// <para>The value is held as two <see cref="UInt128"/> halves; the 32-byte little-endian form
/// (<see cref="IBinaryInteger{TSelf}.TryWriteLittleEndian"/>) is the lower half's 16 bytes, little-endian, then the upper half's.</para>
/// <para>Unchecked operators wrap modulo 2^256, like <see cref="UInt128"/>'s; the <c>checked</c> operators throw
/// <see cref="OverflowException"/>. Division by zero throws <see cref="DivideByZeroException"/>.</para>
/// <para>Text: the canonical text of the spec ("Canonical text": decimal, no leading zeros). Formatting accepts only a null or empty
/// format string (any other throws <see cref="FormatException"/>). The <see cref="IFormatProvider"/> is ignored and the text is always
/// invariant. <see cref="NumberStyles"/> arguments are ignored: parsing always accepts exactly the canonical grammar, so it rejects
/// white space, <c>+</c>, leading zeros (except a lone <c>0</c>), <c>-0</c> and an empty input with <see cref="FormatException"/>,
/// and a well-formed value out of range (including any negative value) with <see cref="OverflowException"/>.</para>
/// </remarks>
[StructLayout(LayoutKind.Sequential)]
public readonly struct UInt256
    : IBinaryInteger<UInt256>,
      IUnsignedNumber<UInt256>,
      IMinMaxValue<UInt256>
{
    private const int Size = 32;

    private readonly UInt128 _lower;
    private readonly UInt128 _upper;

    /// <summary>Creates a value from its upper and lower 128 bits: the value is <paramref name="upper"/> × 2^128 + <paramref name="lower"/>.</summary>
    public UInt256(UInt128 upper, UInt128 lower)
    {
        _lower = lower;
        _upper = upper;
    }

    internal UInt128 Lower => _lower;

    internal UInt128 Upper => _upper;

    private static readonly UInt256 MaxDiv10 = DivRemSmall(MaxValue, 10, out _);
    private static readonly ulong MaxMod10 = DivRemSmallRemainder(MaxValue, 10);
    private static readonly double TwoPow256 = Math.ScaleB(1.0, 256);
    private static readonly UInt256 DecimalMax = new(0, new UInt128(uint.MaxValue, ulong.MaxValue));

    // ---------------------------------------------------------------- constants

    /// <summary>0.</summary>
    public static UInt256 Zero => default;

    /// <summary>1.</summary>
    public static UInt256 One => new(0, 1);

    /// <summary>The smallest value, 0.</summary>
    public static UInt256 MinValue => default;

    /// <summary>The largest value, 2^256 − 1.</summary>
    public static UInt256 MaxValue => new(UInt128.MaxValue, UInt128.MaxValue);

    static UInt256 IBinaryNumber<UInt256>.AllBitsSet => MaxValue;

    static UInt256 IAdditiveIdentity<UInt256, UInt256>.AdditiveIdentity => Zero;

    static UInt256 IMultiplicativeIdentity<UInt256, UInt256>.MultiplicativeIdentity => One;

    static int INumberBase<UInt256>.Radix => 2;

    // ---------------------------------------------------------------- limb helpers

    private static void ToLimbs(UInt256 value, Span<ulong> limbs)
    {
        limbs[0] = (ulong)value._lower;
        limbs[1] = (ulong)(value._lower >> 64);
        limbs[2] = (ulong)value._upper;
        limbs[3] = (ulong)(value._upper >> 64);
    }

    private static UInt256 FromLimbs(ReadOnlySpan<ulong> limbs) =>
        new(new UInt128(limbs[3], limbs[2]), new UInt128(limbs[1], limbs[0]));

    internal static UInt256 Add(UInt256 left, UInt256 right, out bool carry)
    {
        UInt128 lower = left._lower + right._lower;
        bool carryLower = lower < left._lower;
        UInt128 upperSum = left._upper + right._upper;
        bool carryUpper = upperSum < left._upper;
        UInt128 upper = carryLower ? upperSum + 1 : upperSum;
        carry = carryUpper || (carryLower && upper == 0);
        return new UInt256(upper, lower);
    }

    internal static UInt256 Subtract(UInt256 left, UInt256 right, out bool borrow)
    {
        UInt128 lower = left._lower - right._lower;
        bool borrowLower = left._lower < right._lower;
        UInt128 upperDiff = left._upper - right._upper;
        bool borrowUpper = left._upper < right._upper;
        UInt128 upper = borrowLower ? upperDiff - 1 : upperDiff;
        borrow = borrowUpper || (borrowLower && upperDiff == 0);
        return new UInt256(upper, lower);
    }

    /// <summary>The full 512-bit product: <paramref name="high"/> × 2^256 + <paramref name="low"/>.</summary>
    internal static void MultiplyFull(UInt256 left, UInt256 right, out UInt256 high, out UInt256 low)
    {
        Span<ulong> a = stackalloc ulong[4];
        Span<ulong> b = stackalloc ulong[4];
        Span<ulong> r = stackalloc ulong[8];
        r.Clear();
        ToLimbs(left, a);
        ToLimbs(right, b);
        for (int i = 0; i < 4; i++)
        {
            ulong carry = 0;
            for (int j = 0; j < 4; j++)
            {
                // At most (2^64 − 1)^2 + 2 × (2^64 − 1) = 2^128 − 1, so the sum never overflows.
                UInt128 t = ((UInt128)a[i] * b[j]) + r[i + j] + carry;
                r[i + j] = (ulong)t;
                carry = (ulong)(t >> 64);
            }

            r[i + 4] = carry;
        }

        low = FromLimbs(r[..4]);
        high = FromLimbs(r[4..]);
    }

    /// <summary>Quotient and remainder of a division by a 64-bit divisor.</summary>
    internal static UInt256 DivRemSmall(UInt256 value, ulong divisor, out ulong remainder)
    {
        Span<ulong> limbs = stackalloc ulong[4];
        ToLimbs(value, limbs);
        ulong rem = 0;
        for (int i = 3; i >= 0; i--)
        {
            UInt128 current = ((UInt128)rem << 64) | limbs[i];
            limbs[i] = (ulong)(current / divisor);
            rem = (ulong)(current % divisor);
        }

        remainder = rem;
        return FromLimbs(limbs);
    }

    private static ulong DivRemSmallRemainder(UInt256 value, ulong divisor)
    {
        DivRemSmall(value, divisor, out ulong remainder);
        return remainder;
    }

    /// <summary>Unsigned division by shift and subtract (restoring division). Throws <see cref="DivideByZeroException"/> for a zero divisor.</summary>
    internal static UInt256 DivRemCore(UInt256 left, UInt256 right, out UInt256 remainder)
    {
        if (right == Zero)
        {
            throw new DivideByZeroException();
        }

        if (left < right)
        {
            remainder = left;
            return Zero;
        }

        if (left._upper == 0)
        {
            // Both fit in 128 bits (right ≤ left).
            remainder = new UInt256(0, left._lower % right._lower);
            return new UInt256(0, left._lower / right._lower);
        }

        int shift = LeadingZeroCountInt(right) - LeadingZeroCountInt(left);
        UInt256 divisor = right << shift;
        UInt256 quotient = Zero;
        UInt256 rem = left;
        for (int i = shift; i >= 0; i--)
        {
            if (rem >= divisor)
            {
                rem -= divisor;
                quotient |= One << i;
            }

            divisor >>= 1;
        }

        remainder = rem;
        return quotient;
    }

    internal static int LeadingZeroCountInt(UInt256 value) =>
        value._upper != 0 ? (int)UInt128.LeadingZeroCount(value._upper) : 128 + (int)UInt128.LeadingZeroCount(value._lower);

    internal static int TrailingZeroCountInt(UInt256 value) =>
        value._lower != 0 ? (int)UInt128.TrailingZeroCount(value._lower) : 128 + (int)UInt128.TrailingZeroCount(value._upper);

    // ---------------------------------------------------------------- arithmetic operators

    /// <summary>Adds, wrapping modulo 2^256.</summary>
    public static UInt256 operator +(UInt256 left, UInt256 right) => Add(left, right, out _);

    /// <summary>Adds; throws <see cref="OverflowException"/> if the sum exceeds <see cref="MaxValue"/>.</summary>
    public static UInt256 operator checked +(UInt256 left, UInt256 right)
    {
        UInt256 sum = Add(left, right, out bool carry);
        return carry ? throw new OverflowException() : sum;
    }

    /// <summary>Subtracts, wrapping modulo 2^256.</summary>
    public static UInt256 operator -(UInt256 left, UInt256 right) => Subtract(left, right, out _);

    /// <summary>Subtracts; throws <see cref="OverflowException"/> if the difference is negative.</summary>
    public static UInt256 operator checked -(UInt256 left, UInt256 right)
    {
        UInt256 difference = Subtract(left, right, out bool borrow);
        return borrow ? throw new OverflowException() : difference;
    }

    /// <summary>Multiplies, wrapping modulo 2^256.</summary>
    public static UInt256 operator *(UInt256 left, UInt256 right)
    {
        MultiplyFull(left, right, out _, out UInt256 low);
        return low;
    }

    /// <summary>Multiplies; throws <see cref="OverflowException"/> if the product exceeds <see cref="MaxValue"/>.</summary>
    public static UInt256 operator checked *(UInt256 left, UInt256 right)
    {
        MultiplyFull(left, right, out UInt256 high, out UInt256 low);
        return high != Zero ? throw new OverflowException() : low;
    }

    /// <summary>Divides, truncating; throws <see cref="DivideByZeroException"/> for a zero divisor.</summary>
    public static UInt256 operator /(UInt256 left, UInt256 right) => DivRemCore(left, right, out _);

    /// <summary>The remainder of <c>left / right</c>; throws <see cref="DivideByZeroException"/> for a zero divisor.</summary>
    public static UInt256 operator %(UInt256 left, UInt256 right)
    {
        DivRemCore(left, right, out UInt256 remainder);
        return remainder;
    }

    /// <summary>Adds one, wrapping from <see cref="MaxValue"/> to 0.</summary>
    public static UInt256 operator ++(UInt256 value) => value + One;

    /// <summary>Adds one; throws <see cref="OverflowException"/> at <see cref="MaxValue"/>.</summary>
    public static UInt256 operator checked ++(UInt256 value) => checked(value + One);

    /// <summary>Subtracts one, wrapping from 0 to <see cref="MaxValue"/>.</summary>
    public static UInt256 operator --(UInt256 value) => value - One;

    /// <summary>Subtracts one; throws <see cref="OverflowException"/> at 0.</summary>
    public static UInt256 operator checked --(UInt256 value) => checked(value - One);

    /// <summary>Negates modulo 2^256 (0 − value), as <see cref="UInt128"/>'s unary minus does.</summary>
    public static UInt256 operator -(UInt256 value) => Zero - value;

    /// <summary>Negates; throws <see cref="OverflowException"/> for any value but 0.</summary>
    public static UInt256 operator checked -(UInt256 value) => checked(Zero - value);

    /// <summary>Returns the value.</summary>
    public static UInt256 operator +(UInt256 value) => value;

    // ---------------------------------------------------------------- bitwise and shift operators

    /// <summary>Bitwise AND.</summary>
    public static UInt256 operator &(UInt256 left, UInt256 right) => new(left._upper & right._upper, left._lower & right._lower);

    /// <summary>Bitwise OR.</summary>
    public static UInt256 operator |(UInt256 left, UInt256 right) => new(left._upper | right._upper, left._lower | right._lower);

    /// <summary>Bitwise exclusive OR.</summary>
    public static UInt256 operator ^(UInt256 left, UInt256 right) => new(left._upper ^ right._upper, left._lower ^ right._lower);

    /// <summary>Bitwise complement.</summary>
    public static UInt256 operator ~(UInt256 value) => new(~value._upper, ~value._lower);

    /// <summary>Shifts left by <paramref name="shiftAmount"/> &amp; 255 bits, as .NET masks shift counts to the type's width.</summary>
    public static UInt256 operator <<(UInt256 value, int shiftAmount)
    {
        int s = shiftAmount & 255;
        if (s == 0)
        {
            return value;
        }

        if (s >= 128)
        {
            return new UInt256(value._lower << (s - 128), 0);
        }

        return new UInt256((value._upper << s) | (value._lower >> (128 - s)), value._lower << s);
    }

    /// <summary>Shifts right by <paramref name="shiftAmount"/> &amp; 255 bits, filling with zeros.</summary>
    public static UInt256 operator >>(UInt256 value, int shiftAmount)
    {
        int s = shiftAmount & 255;
        if (s == 0)
        {
            return value;
        }

        if (s >= 128)
        {
            return new UInt256(0, value._upper >> (s - 128));
        }

        return new UInt256(value._upper >> s, (value._lower >> s) | (value._upper << (128 - s)));
    }

    /// <summary>Shifts right by <paramref name="shiftAmount"/> &amp; 255 bits, filling with zeros (the same as <c>&gt;&gt;</c> for an unsigned type).</summary>
    public static UInt256 operator >>>(UInt256 value, int shiftAmount) => value >> shiftAmount;

    // ---------------------------------------------------------------- comparison

    /// <inheritdoc/>
    public static bool operator ==(UInt256 left, UInt256 right) => left._lower == right._lower && left._upper == right._upper;

    /// <inheritdoc/>
    public static bool operator !=(UInt256 left, UInt256 right) => !(left == right);

    /// <inheritdoc/>
    public static bool operator <(UInt256 left, UInt256 right) =>
        left._upper < right._upper || (left._upper == right._upper && left._lower < right._lower);

    /// <inheritdoc/>
    public static bool operator >(UInt256 left, UInt256 right) => right < left;

    /// <inheritdoc/>
    public static bool operator <=(UInt256 left, UInt256 right) => !(right < left);

    /// <inheritdoc/>
    public static bool operator >=(UInt256 left, UInt256 right) => !(left < right);

    /// <inheritdoc/>
    public int CompareTo(UInt256 other) => this < other ? -1 : this > other ? 1 : 0;

    /// <summary>Compares with another <see cref="UInt256"/>; null sorts first; any other type throws <see cref="ArgumentException"/>.</summary>
    public int CompareTo(object? obj) => obj switch
    {
        null => 1,
        UInt256 other => CompareTo(other),
        _ => throw new ArgumentException("The object is not a UInt256.", nameof(obj)),
    };

    /// <inheritdoc/>
    public bool Equals(UInt256 other) => this == other;

    /// <inheritdoc/>
    public override bool Equals([NotNullWhen(true)] object? obj) => obj is UInt256 other && this == other;

    /// <inheritdoc/>
    public override int GetHashCode() => HashCode.Combine(_lower, _upper);

    // ---------------------------------------------------------------- number functions

    /// <summary>Quotient and remainder; throws <see cref="DivideByZeroException"/> for a zero divisor.</summary>
    public static (UInt256 Quotient, UInt256 Remainder) DivRem(UInt256 left, UInt256 right)
    {
        UInt256 quotient = DivRemCore(left, right, out UInt256 remainder);
        return (quotient, remainder);
    }

    /// <summary>The number of leading zero bits (256 for 0).</summary>
    public static UInt256 LeadingZeroCount(UInt256 value) => (uint)LeadingZeroCountInt(value);

    /// <summary>The number of trailing zero bits (256 for 0).</summary>
    public static UInt256 TrailingZeroCount(UInt256 value) => (uint)TrailingZeroCountInt(value);

    /// <summary>The number of set bits.</summary>
    public static UInt256 PopCount(UInt256 value) => (uint)(UInt128.PopCount(value._lower) + UInt128.PopCount(value._upper));

    /// <summary>Rotates left by <paramref name="rotateAmount"/> &amp; 255 bits.</summary>
    public static UInt256 RotateLeft(UInt256 value, int rotateAmount) => (value << rotateAmount) | (value >> (256 - rotateAmount));

    /// <summary>Rotates right by <paramref name="rotateAmount"/> &amp; 255 bits.</summary>
    public static UInt256 RotateRight(UInt256 value, int rotateAmount) => (value >> rotateAmount) | (value << (256 - rotateAmount));

    /// <summary>True when exactly one bit is set.</summary>
    public static bool IsPow2(UInt256 value) => PopCount(value) == One;

    /// <summary>The base-2 logarithm, rounded down; 0 for 0, as <see cref="UInt128.Log2(UInt128)"/> returns.</summary>
    public static UInt256 Log2(UInt256 value) => (uint)(255 - LeadingZeroCountInt(value | One));

    /// <summary>Clamps to [<paramref name="min"/>, <paramref name="max"/>]; throws <see cref="ArgumentException"/> if min &gt; max.</summary>
    public static UInt256 Clamp(UInt256 value, UInt256 min, UInt256 max)
    {
        if (min > max)
        {
            throw new ArgumentException("min is greater than max.", nameof(min));
        }

        return value < min ? min : value > max ? max : value;
    }

    /// <summary>The larger of two values.</summary>
    public static UInt256 Max(UInt256 x, UInt256 y) => x >= y ? x : y;

    /// <summary>The smaller of two values.</summary>
    public static UInt256 Min(UInt256 x, UInt256 y) => x <= y ? x : y;

    /// <summary>0 for 0, otherwise 1.</summary>
    public static int Sign(UInt256 value) => value == Zero ? 0 : 1;

    /// <summary>True when the value is even.</summary>
    public static bool IsEvenInteger(UInt256 value) => ((ulong)value._lower & 1) == 0;

    /// <summary>True when the value is odd.</summary>
    public static bool IsOddInteger(UInt256 value) => ((ulong)value._lower & 1) != 0;

    static UInt256 INumberBase<UInt256>.Abs(UInt256 value) => value;

    static UInt256 INumber<UInt256>.CopySign(UInt256 value, UInt256 sign) => value;

    static UInt256 INumber<UInt256>.MaxNumber(UInt256 x, UInt256 y) => Max(x, y);

    static UInt256 INumber<UInt256>.MinNumber(UInt256 x, UInt256 y) => Min(x, y);

    static UInt256 INumberBase<UInt256>.MaxMagnitude(UInt256 x, UInt256 y) => Max(x, y);

    static UInt256 INumberBase<UInt256>.MaxMagnitudeNumber(UInt256 x, UInt256 y) => Max(x, y);

    static UInt256 INumberBase<UInt256>.MinMagnitude(UInt256 x, UInt256 y) => Min(x, y);

    static UInt256 INumberBase<UInt256>.MinMagnitudeNumber(UInt256 x, UInt256 y) => Min(x, y);

    static bool INumberBase<UInt256>.IsCanonical(UInt256 value) => true;

    static bool INumberBase<UInt256>.IsComplexNumber(UInt256 value) => false;

    static bool INumberBase<UInt256>.IsFinite(UInt256 value) => true;

    static bool INumberBase<UInt256>.IsImaginaryNumber(UInt256 value) => false;

    static bool INumberBase<UInt256>.IsInfinity(UInt256 value) => false;

    static bool INumberBase<UInt256>.IsInteger(UInt256 value) => true;

    static bool INumberBase<UInt256>.IsNaN(UInt256 value) => false;

    static bool INumberBase<UInt256>.IsNegative(UInt256 value) => false;

    static bool INumberBase<UInt256>.IsNegativeInfinity(UInt256 value) => false;

    static bool INumberBase<UInt256>.IsNormal(UInt256 value) => value != Zero;

    static bool INumberBase<UInt256>.IsPositive(UInt256 value) => true;

    static bool INumberBase<UInt256>.IsPositiveInfinity(UInt256 value) => false;

    static bool INumberBase<UInt256>.IsRealNumber(UInt256 value) => true;

    static bool INumberBase<UInt256>.IsSubnormal(UInt256 value) => false;

    static bool INumberBase<UInt256>.IsZero(UInt256 value) => value == Zero;

    // ---------------------------------------------------------------- bytes

    int IBinaryInteger<UInt256>.GetByteCount() => Size;

    int IBinaryInteger<UInt256>.GetShortestBitLength() => 256 - LeadingZeroCountInt(this);

    bool IBinaryInteger<UInt256>.TryWriteBigEndian(Span<byte> destination, out int bytesWritten)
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

    bool IBinaryInteger<UInt256>.TryWriteLittleEndian(Span<byte> destination, out int bytesWritten)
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

    static bool IBinaryInteger<UInt256>.TryReadBigEndian(ReadOnlySpan<byte> source, bool isUnsigned, out UInt256 value) =>
        TryReadBytes(source, isUnsigned, bigEndian: true, out value);

    static bool IBinaryInteger<UInt256>.TryReadLittleEndian(ReadOnlySpan<byte> source, bool isUnsigned, out UInt256 value) =>
        TryReadBytes(source, isUnsigned, bigEndian: false, out value);

    /// <summary>
    /// Reads a two's-complement (or, when <paramref name="isUnsigned"/>, unsigned) integer of any length into its 256-bit pattern.
    /// <paramref name="negative"/> tells whether the value read is negative. Returns false when the value needs more than 256 bits
    /// of the same signedness (that is, more than 32 bytes once sign or zero extension bytes are removed).
    /// </summary>
    internal static bool TryReadPattern(ReadOnlySpan<byte> source, bool isUnsigned, bool bigEndian, out UInt256 pattern, out bool negative)
    {
        pattern = Zero;
        negative = false;
        if (source.IsEmpty)
        {
            return true;
        }

        byte mostSignificant = bigEndian ? source[0] : source[^1];
        negative = !isUnsigned && mostSignificant >= 0x80;
        byte extension = negative ? (byte)0xFF : (byte)0x00;

        Span<byte> buffer = stackalloc byte[Size];
        buffer.Fill(extension);
        if (source.Length > Size)
        {
            ReadOnlySpan<byte> excess = bigEndian ? source[..^Size] : source[Size..];
            if (excess.ContainsAnyExcept(extension))
            {
                return false;
            }

            source = bigEndian ? source[^Size..] : source[..Size];
        }

        if (bigEndian)
        {
            source.CopyTo(buffer[(Size - source.Length)..]);
            pattern = new UInt256(BinaryPrimitives.ReadUInt128BigEndian(buffer), BinaryPrimitives.ReadUInt128BigEndian(buffer[16..]));
        }
        else
        {
            source.CopyTo(buffer);
            pattern = new UInt256(BinaryPrimitives.ReadUInt128LittleEndian(buffer[16..]), BinaryPrimitives.ReadUInt128LittleEndian(buffer));
        }

        return true;
    }

    private static bool TryReadBytes(ReadOnlySpan<byte> source, bool isUnsigned, bool bigEndian, out UInt256 value)
    {
        if (!TryReadPattern(source, isUnsigned, bigEndian, out UInt256 pattern, out bool negative) || negative)
        {
            value = Zero;
            return false;
        }

        value = pattern;
        return true;
    }

    // ---------------------------------------------------------------- formatting

    /// <summary>The most decimal digits a 256-bit magnitude has (2^256 − 1 has 78).</summary>
    internal const int MaxDigits = 78;

    internal static void ValidateFormat(ReadOnlySpan<char> format)
    {
        if (!format.IsEmpty)
        {
            throw new FormatException("Only the canonical format (a null or empty format string) is supported.");
        }
    }

    /// <summary>Writes <c>[-]digits</c> for a magnitude, allocation-free.</summary>
    internal static bool TryFormatMagnitude<TChar>(UInt256 magnitude, bool negative, Span<TChar> destination, out int written)
        where TChar : unmanaged, IBinaryInteger<TChar>
    {
        Span<byte> digits = stackalloc byte[MaxDigits];
        int count = 0;
        UInt256 value = magnitude;
        do
        {
            value = DivRemSmall(value, 10, out ulong digit);
            digits[MaxDigits - 1 - count] = (byte)digit;
            count++;
        }
        while (value != Zero);

        int length = count + (negative ? 1 : 0);
        if (destination.Length < length)
        {
            written = 0;
            return false;
        }

        int position = 0;
        if (negative)
        {
            destination[position++] = TChar.CreateTruncating((int)'-');
        }

        for (int i = MaxDigits - count; i < MaxDigits; i++)
        {
            destination[position++] = TChar.CreateTruncating('0' + digits[i]);
        }

        written = length;
        return true;
    }

    /// <summary>The canonical text: decimal digits with no leading zeros.</summary>
    public override string ToString()
    {
        Span<char> buffer = stackalloc char[MaxDigits];
        TryFormatMagnitude(this, false, buffer, out int written);
        return new string(buffer[..written]);
    }

    /// <summary>The canonical text. <paramref name="format"/> must be null or empty; <paramref name="formatProvider"/> is ignored (always invariant).</summary>
    public string ToString(string? format, IFormatProvider? formatProvider)
    {
        ValidateFormat(format);
        return ToString();
    }

    /// <summary>Writes the canonical text as UTF-16, allocation-free. <paramref name="format"/> must be empty; <paramref name="provider"/> is ignored.</summary>
    public bool TryFormat(Span<char> destination, out int charsWritten, ReadOnlySpan<char> format = default, IFormatProvider? provider = null)
    {
        ValidateFormat(format);
        return TryFormatMagnitude(this, false, destination, out charsWritten);
    }

    /// <summary>Writes the canonical text as UTF-8, allocation-free. <paramref name="format"/> must be empty; <paramref name="provider"/> is ignored.</summary>
    public bool TryFormat(Span<byte> utf8Destination, out int bytesWritten, ReadOnlySpan<char> format = default, IFormatProvider? provider = null)
    {
        ValidateFormat(format);
        return TryFormatMagnitude(this, false, utf8Destination, out bytesWritten);
    }

    // ---------------------------------------------------------------- parsing

    internal enum ParseStatus
    {
        Success,
        Format,
        Overflow,
    }

    /// <summary>Parses the canonical grammar <c>-?(0|[1-9][0-9]*)</c>, rejecting <c>-0</c>, into a sign and a 256-bit magnitude.</summary>
    internal static ParseStatus ParseMagnitude<TChar>(ReadOnlySpan<TChar> text, out bool negative, out UInt256 magnitude)
        where TChar : unmanaged, IBinaryInteger<TChar>
    {
        negative = false;
        magnitude = Zero;
        int start = 0;
        if (!text.IsEmpty && int.CreateTruncating(text[0]) == '-')
        {
            negative = true;
            start = 1;
        }

        int digitCount = text.Length - start;
        if (digitCount == 0)
        {
            return ParseStatus.Format;
        }

        for (int i = start; i < text.Length; i++)
        {
            if ((uint)(int.CreateTruncating(text[i]) - '0') > 9)
            {
                return ParseStatus.Format;
            }
        }

        if (int.CreateTruncating(text[start]) == '0' && (digitCount > 1 || negative))
        {
            return ParseStatus.Format;
        }

        UInt256 value = Zero;
        for (int i = start; i < text.Length; i++)
        {
            ulong digit = (ulong)(int.CreateTruncating(text[i]) - '0');
            if (value > MaxDiv10 || (value == MaxDiv10 && digit > MaxMod10))
            {
                return ParseStatus.Overflow;
            }

            value = (value << 3) + (value << 1) + new UInt256(0, digit);
        }

        magnitude = value;
        return ParseStatus.Success;
    }

    private static ParseStatus ParseCore<TChar>(ReadOnlySpan<TChar> text, out UInt256 result)
        where TChar : unmanaged, IBinaryInteger<TChar>
    {
        ParseStatus status = ParseMagnitude(text, out bool negative, out result);
        if (status == ParseStatus.Success && negative)
        {
            result = Zero;
            return ParseStatus.Overflow;
        }

        return status;
    }

    internal static Exception ParseException(ParseStatus status) => status == ParseStatus.Overflow
        ? new OverflowException("The value is outside the type's range.")
        : new FormatException("The text is not a canonical integer.");

    /// <summary>Parses canonical UTF-16 text. Throws <see cref="FormatException"/> or <see cref="OverflowException"/>.</summary>
    public static UInt256 Parse(ReadOnlySpan<char> s)
    {
        ParseStatus status = ParseCore(s, out UInt256 result);
        return status == ParseStatus.Success ? result : throw ParseException(status);
    }

    /// <summary>Parses canonical UTF-8 text. Throws <see cref="FormatException"/> or <see cref="OverflowException"/>.</summary>
    public static UInt256 Parse(ReadOnlySpan<byte> utf8Text)
    {
        ParseStatus status = ParseCore(utf8Text, out UInt256 result);
        return status == ParseStatus.Success ? result : throw ParseException(status);
    }

    /// <summary>Parses canonical text. Throws <see cref="ArgumentNullException"/>, <see cref="FormatException"/> or <see cref="OverflowException"/>.</summary>
    public static UInt256 Parse(string s)
    {
        ArgumentNullException.ThrowIfNull(s);
        return Parse(s.AsSpan());
    }

    /// <summary>Parses canonical UTF-16 text; false for malformed or out-of-range text.</summary>
    public static bool TryParse(ReadOnlySpan<char> s, out UInt256 result) => ParseCore(s, out result) == ParseStatus.Success;

    /// <summary>Parses canonical UTF-8 text; false for malformed or out-of-range text.</summary>
    public static bool TryParse(ReadOnlySpan<byte> utf8Text, out UInt256 result) => ParseCore(utf8Text, out result) == ParseStatus.Success;

    /// <summary>Parses canonical text; false for null, malformed or out-of-range text.</summary>
    public static bool TryParse([NotNullWhen(true)] string? s, out UInt256 result)
    {
        if (s is null)
        {
            result = Zero;
            return false;
        }

        return TryParse(s.AsSpan(), out result);
    }

    /// <summary>Parses canonical text; <paramref name="provider"/> is ignored.</summary>
    public static UInt256 Parse(string s, IFormatProvider? provider) => Parse(s);

    /// <summary>Parses canonical text; <paramref name="style"/> and <paramref name="provider"/> are ignored.</summary>
    public static UInt256 Parse(string s, NumberStyles style, IFormatProvider? provider) => Parse(s);

    /// <summary>Parses canonical text; <paramref name="provider"/> is ignored.</summary>
    public static UInt256 Parse(ReadOnlySpan<char> s, IFormatProvider? provider) => Parse(s);

    /// <summary>Parses canonical text; <paramref name="style"/> and <paramref name="provider"/> are ignored.</summary>
    public static UInt256 Parse(ReadOnlySpan<char> s, NumberStyles style, IFormatProvider? provider) => Parse(s);

    /// <summary>Parses canonical UTF-8 text; <paramref name="provider"/> is ignored.</summary>
    public static UInt256 Parse(ReadOnlySpan<byte> utf8Text, IFormatProvider? provider) => Parse(utf8Text);

    /// <summary>Parses canonical UTF-8 text; <paramref name="style"/> and <paramref name="provider"/> are ignored.</summary>
    public static UInt256 Parse(ReadOnlySpan<byte> utf8Text, NumberStyles style, IFormatProvider? provider) => Parse(utf8Text);

    /// <summary>Parses canonical text; <paramref name="provider"/> is ignored.</summary>
    public static bool TryParse([NotNullWhen(true)] string? s, IFormatProvider? provider, out UInt256 result) => TryParse(s, out result);

    /// <summary>Parses canonical text; <paramref name="style"/> and <paramref name="provider"/> are ignored.</summary>
    public static bool TryParse([NotNullWhen(true)] string? s, NumberStyles style, IFormatProvider? provider, out UInt256 result) => TryParse(s, out result);

    /// <summary>Parses canonical text; <paramref name="provider"/> is ignored.</summary>
    public static bool TryParse(ReadOnlySpan<char> s, IFormatProvider? provider, out UInt256 result) => TryParse(s, out result);

    /// <summary>Parses canonical text; <paramref name="style"/> and <paramref name="provider"/> are ignored.</summary>
    public static bool TryParse(ReadOnlySpan<char> s, NumberStyles style, IFormatProvider? provider, out UInt256 result) => TryParse(s, out result);

    /// <summary>Parses canonical UTF-8 text; <paramref name="provider"/> is ignored.</summary>
    public static bool TryParse(ReadOnlySpan<byte> utf8Text, IFormatProvider? provider, out UInt256 result) => TryParse(utf8Text, out result);

    /// <summary>Parses canonical UTF-8 text; <paramref name="style"/> and <paramref name="provider"/> are ignored.</summary>
    public static bool TryParse(ReadOnlySpan<byte> utf8Text, NumberStyles style, IFormatProvider? provider, out UInt256 result) => TryParse(utf8Text, out result);

    // ---------------------------------------------------------------- floating-point helpers

    /// <summary>
    /// Rounds a magnitude to <paramref name="precision"/> significant bits (at most 53), ties to even, and returns it as an exact
    /// <see cref="double"/>. IEEE 754-2019's default rounding attribute is roundTiesToEven (clause 4.3.3); .NET's conversions round
    /// to nearest, ties to even (https://learn.microsoft.com/en-us/dotnet/standard/base-types/conversion-tables).
    /// </summary>
    internal static double RoundToDouble(UInt256 magnitude, int precision)
    {
        if (magnitude == Zero)
        {
            return 0.0;
        }

        int bitLength = 256 - LeadingZeroCountInt(magnitude);
        if (bitLength <= precision)
        {
            return (ulong)magnitude._lower;
        }

        int shift = bitLength - precision;
        UInt256 kept = magnitude >> shift;
        UInt256 remainder = magnitude - (kept << shift);
        UInt256 half = One << (shift - 1);
        if (remainder > half || (remainder == half && IsOddInteger(kept)))
        {
            kept += One;
            if (kept == One << precision)
            {
                kept >>= 1;
                shift++;
            }
        }

        return Math.ScaleB((ulong)kept._lower, shift);
    }

    /// <summary>
    /// The integer part of a finite <see cref="double"/> (truncated toward zero) as a sign and magnitude.
    /// False when the magnitude is 2^256 or more, or the value is NaN or infinite.
    /// </summary>
    internal static bool TryTruncate(double value, out bool negative, out UInt256 magnitude)
    {
        negative = double.IsNegative(value);
        magnitude = Zero;
        if (!double.IsFinite(value))
        {
            return false;
        }

        ulong bits = BitConverter.DoubleToUInt64Bits(value);
        int biasedExponent = (int)((bits >> 52) & 0x7FF);
        if (biasedExponent < 1023)
        {
            return true;
        }

        ulong significand = (bits & 0xF_FFFF_FFFF_FFFFUL) | (1UL << 52);
        int exponent = biasedExponent - 1075;
        if (exponent <= 0)
        {
            magnitude = new UInt256(0, significand >> -exponent);
            return true;
        }

        if (exponent > 256 - 53)
        {
            return false;
        }

        magnitude = new UInt256(0, significand) << exponent;
        return true;
    }

    internal static UInt256 FromTruncatedDecimal(decimal value, out bool negative)
    {
        decimal truncated = decimal.Truncate(value);
        Span<int> bits = stackalloc int[4];
        decimal.GetBits(truncated, bits);
        negative = truncated < 0;
        return new UInt256(0, new UInt128((uint)bits[2], ((ulong)(uint)bits[1] << 32) | (uint)bits[0]));
    }

    internal static decimal ToDecimalMagnitude(UInt256 magnitude, bool negative)
    {
        if (magnitude > DecimalMax)
        {
            throw new OverflowException("The value is outside decimal's range.");
        }

        ulong low = (ulong)magnitude._lower;
        uint high = (uint)(magnitude._lower >> 64);
        return new decimal((int)(uint)low, (int)(uint)(low >> 32), (int)high, negative, 0);
    }

    // ---------------------------------------------------------------- conversions: integers

    /// <summary>Converts losslessly.</summary>
    public static implicit operator UInt256(byte value) => new(0, value);

    /// <summary>Converts losslessly.</summary>
    public static implicit operator UInt256(ushort value) => new(0, value);

    /// <summary>Converts losslessly.</summary>
    public static implicit operator UInt256(uint value) => new(0, value);

    /// <summary>Converts losslessly.</summary>
    public static implicit operator UInt256(ulong value) => new(0, value);

    /// <summary>Converts losslessly.</summary>
    public static implicit operator UInt256(nuint value) => new(0, value);

    /// <summary>Converts losslessly.</summary>
    public static implicit operator UInt256(char value) => new(0, value);

    /// <summary>Converts losslessly.</summary>
    public static implicit operator UInt256(UInt128 value) => new(0, value);

    /// <summary>Converts, sign-extending a negative value (wraps modulo 2^256), as <see cref="UInt128"/>'s explicit conversions do.</summary>
    public static explicit operator UInt256(sbyte value) => FromInt128(value);

    /// <summary>Converts; throws <see cref="OverflowException"/> for a negative value.</summary>
    public static explicit operator checked UInt256(sbyte value) => FromInt128Checked(value);

    /// <summary>Converts, sign-extending a negative value (wraps modulo 2^256).</summary>
    public static explicit operator UInt256(short value) => FromInt128(value);

    /// <summary>Converts; throws <see cref="OverflowException"/> for a negative value.</summary>
    public static explicit operator checked UInt256(short value) => FromInt128Checked(value);

    /// <summary>Converts, sign-extending a negative value (wraps modulo 2^256).</summary>
    public static explicit operator UInt256(int value) => FromInt128(value);

    /// <summary>Converts; throws <see cref="OverflowException"/> for a negative value.</summary>
    public static explicit operator checked UInt256(int value) => FromInt128Checked(value);

    /// <summary>Converts, sign-extending a negative value (wraps modulo 2^256).</summary>
    public static explicit operator UInt256(long value) => FromInt128(value);

    /// <summary>Converts; throws <see cref="OverflowException"/> for a negative value.</summary>
    public static explicit operator checked UInt256(long value) => FromInt128Checked(value);

    /// <summary>Converts, sign-extending a negative value (wraps modulo 2^256).</summary>
    public static explicit operator UInt256(nint value) => FromInt128(value);

    /// <summary>Converts; throws <see cref="OverflowException"/> for a negative value.</summary>
    public static explicit operator checked UInt256(nint value) => FromInt128Checked(value);

    /// <summary>Converts, sign-extending a negative value (wraps modulo 2^256).</summary>
    public static explicit operator UInt256(Int128 value) => FromInt128(value);

    /// <summary>Converts; throws <see cref="OverflowException"/> for a negative value.</summary>
    public static explicit operator checked UInt256(Int128 value) => FromInt128Checked(value);

    private static UInt256 FromInt128(Int128 value) => new(Int128.IsNegative(value) ? UInt128.MaxValue : 0, (UInt128)value);

    private static UInt256 FromInt128Checked(Int128 value) =>
        Int128.IsNegative(value) ? throw new OverflowException() : new UInt256(0, (UInt128)value);

    /// <summary>Keeps the low 8 bits.</summary>
    public static explicit operator byte(UInt256 value) => (byte)value._lower;

    /// <summary>Converts; throws <see cref="OverflowException"/> if out of range.</summary>
    public static explicit operator checked byte(UInt256 value) => value._upper != 0 ? throw new OverflowException() : checked((byte)value._lower);

    /// <summary>Keeps the low 8 bits.</summary>
    public static explicit operator sbyte(UInt256 value) => (sbyte)value._lower;

    /// <summary>Converts; throws <see cref="OverflowException"/> if out of range.</summary>
    public static explicit operator checked sbyte(UInt256 value) => value._upper != 0 ? throw new OverflowException() : checked((sbyte)value._lower);

    /// <summary>Keeps the low 16 bits.</summary>
    public static explicit operator short(UInt256 value) => (short)value._lower;

    /// <summary>Converts; throws <see cref="OverflowException"/> if out of range.</summary>
    public static explicit operator checked short(UInt256 value) => value._upper != 0 ? throw new OverflowException() : checked((short)value._lower);

    /// <summary>Keeps the low 16 bits.</summary>
    public static explicit operator ushort(UInt256 value) => (ushort)value._lower;

    /// <summary>Converts; throws <see cref="OverflowException"/> if out of range.</summary>
    public static explicit operator checked ushort(UInt256 value) => value._upper != 0 ? throw new OverflowException() : checked((ushort)value._lower);

    /// <summary>Keeps the low 16 bits.</summary>
    public static explicit operator char(UInt256 value) => (char)value._lower;

    /// <summary>Converts; throws <see cref="OverflowException"/> if out of range.</summary>
    public static explicit operator checked char(UInt256 value) => value._upper != 0 ? throw new OverflowException() : checked((char)value._lower);

    /// <summary>Keeps the low 32 bits.</summary>
    public static explicit operator int(UInt256 value) => (int)value._lower;

    /// <summary>Converts; throws <see cref="OverflowException"/> if out of range.</summary>
    public static explicit operator checked int(UInt256 value) => value._upper != 0 ? throw new OverflowException() : checked((int)value._lower);

    /// <summary>Keeps the low 32 bits.</summary>
    public static explicit operator uint(UInt256 value) => (uint)value._lower;

    /// <summary>Converts; throws <see cref="OverflowException"/> if out of range.</summary>
    public static explicit operator checked uint(UInt256 value) => value._upper != 0 ? throw new OverflowException() : checked((uint)value._lower);

    /// <summary>Keeps the low 64 bits.</summary>
    public static explicit operator long(UInt256 value) => (long)value._lower;

    /// <summary>Converts; throws <see cref="OverflowException"/> if out of range.</summary>
    public static explicit operator checked long(UInt256 value) => value._upper != 0 ? throw new OverflowException() : checked((long)value._lower);

    /// <summary>Keeps the low 64 bits.</summary>
    public static explicit operator ulong(UInt256 value) => (ulong)value._lower;

    /// <summary>Converts; throws <see cref="OverflowException"/> if out of range.</summary>
    public static explicit operator checked ulong(UInt256 value) => value._upper != 0 ? throw new OverflowException() : checked((ulong)value._lower);

    /// <summary>Keeps the low pointer-size bits.</summary>
    public static explicit operator nint(UInt256 value) => (nint)value._lower;

    /// <summary>Converts; throws <see cref="OverflowException"/> if out of range.</summary>
    public static explicit operator checked nint(UInt256 value) => value._upper != 0 ? throw new OverflowException() : checked((nint)value._lower);

    /// <summary>Keeps the low pointer-size bits.</summary>
    public static explicit operator nuint(UInt256 value) => (nuint)value._lower;

    /// <summary>Converts; throws <see cref="OverflowException"/> if out of range.</summary>
    public static explicit operator checked nuint(UInt256 value) => value._upper != 0 ? throw new OverflowException() : checked((nuint)value._lower);

    /// <summary>Keeps the low 128 bits (reinterpreted as two's complement).</summary>
    public static explicit operator Int128(UInt256 value) => (Int128)value._lower;

    /// <summary>Converts; throws <see cref="OverflowException"/> if out of range.</summary>
    public static explicit operator checked Int128(UInt256 value) => value._upper != 0 ? throw new OverflowException() : checked((Int128)value._lower);

    /// <summary>Keeps the low 128 bits.</summary>
    public static explicit operator UInt128(UInt256 value) => value._lower;

    /// <summary>Converts; throws <see cref="OverflowException"/> if out of range.</summary>
    public static explicit operator checked UInt128(UInt256 value) => value._upper != 0 ? throw new OverflowException() : value._lower;

    /// <summary>Converts losslessly.</summary>
    public static implicit operator BigInteger(UInt256 value)
    {
        Span<byte> bytes = stackalloc byte[Size];
        BinaryPrimitives.WriteUInt128LittleEndian(bytes, value._lower);
        BinaryPrimitives.WriteUInt128LittleEndian(bytes[16..], value._upper);
        return new BigInteger(bytes, isUnsigned: true, isBigEndian: false);
    }

    /// <summary>Converts; throws <see cref="OverflowException"/> when the value is negative or 2^256 or more, as <see cref="BigInteger"/>'s own explicit conversions do.</summary>
    public static explicit operator UInt256(BigInteger value)
    {
        if (value.Sign < 0 || value.GetBitLength() > 256)
        {
            throw new OverflowException("The value is outside UInt256's range.");
        }

        return FromBigIntegerBits(value);
    }

    /// <summary>The low 256 bits of a <see cref="BigInteger"/>'s two's-complement form.</summary>
    internal static UInt256 FromBigIntegerBits(BigInteger value)
    {
        Span<byte> bytes = stackalloc byte[Size + 1];
        BigInteger masked = value & ((BigInteger.One << 256) - 1);
        bytes.Clear();
        masked.TryWriteBytes(bytes, out _, isUnsigned: true, isBigEndian: false);
        return new UInt256(BinaryPrimitives.ReadUInt128LittleEndian(bytes[16..]), BinaryPrimitives.ReadUInt128LittleEndian(bytes));
    }

    // ---------------------------------------------------------------- conversions: floating point and decimal

    /// <summary>
    /// Converts, truncating toward zero and saturating: NaN and values ≤ 0 give 0, values ≥ 2^256 give <see cref="MaxValue"/>,
    /// as <see cref="UInt128"/>'s explicit conversion from <see cref="double"/> does in .NET 10.
    /// </summary>
    public static explicit operator UInt256(double value)
    {
        if (double.IsNaN(value) || value <= 0)
        {
            return Zero;
        }

        return value >= TwoPow256 ? MaxValue : TruncatePositive(value);
    }

    /// <summary>Converts, truncating toward zero; throws <see cref="OverflowException"/> for NaN, values below 0 (including −0.5) and values ≥ 2^256, as <see cref="UInt128"/>'s checked conversion does in .NET 10.</summary>
    public static explicit operator checked UInt256(double value)
    {
        if (double.IsNaN(value) || value < 0 || value >= TwoPow256)
        {
            throw new OverflowException("The value is outside UInt256's range.");
        }

        return TruncatePositive(value);
    }

    private static UInt256 TruncatePositive(double value)
    {
        TryTruncate(value, out _, out UInt256 magnitude);
        return magnitude;
    }

    /// <summary>Converts as from <see cref="double"/> (the widening is exact).</summary>
    public static explicit operator UInt256(float value) => (UInt256)(double)value;

    /// <summary>Converts as from <see cref="double"/> (the widening is exact).</summary>
    public static explicit operator checked UInt256(float value) => checked((UInt256)(double)value);

    /// <summary>Converts as from <see cref="double"/> (the widening is exact).</summary>
    public static explicit operator UInt256(Half value) => (UInt256)(double)value;

    /// <summary>Converts as from <see cref="double"/> (the widening is exact).</summary>
    public static explicit operator checked UInt256(Half value) => checked((UInt256)(double)value);

    /// <summary>Converts, truncating toward zero; throws <see cref="OverflowException"/> when the truncated value is negative, as <see cref="UInt128"/>'s conversion from <see cref="decimal"/> does.</summary>
    public static explicit operator UInt256(decimal value)
    {
        UInt256 magnitude = FromTruncatedDecimal(value, out bool negative);
        return negative ? throw new OverflowException("The value is outside UInt256's range.") : magnitude;
    }

    /// <summary>Converts, correctly rounded to the nearest <see cref="double"/>, ties to even.</summary>
    public static explicit operator double(UInt256 value) => RoundToDouble(value, 53);

    /// <summary>Converts, correctly rounded to the nearest <see cref="float"/>, ties to even (values that round past <see cref="float.MaxValue"/> give infinity).</summary>
    public static explicit operator float(UInt256 value) => (float)RoundToDouble(value, 24);

    /// <summary>Converts, correctly rounded to the nearest <see cref="Half"/>, ties to even (values that round past <see cref="Half.MaxValue"/> give infinity).</summary>
    public static explicit operator Half(UInt256 value) => (Half)RoundToDouble(value, 11);

    /// <summary>Converts exactly; throws <see cref="OverflowException"/> above <see cref="decimal.MaxValue"/>, as <see cref="UInt128"/>'s conversion does.</summary>
    public static explicit operator decimal(UInt256 value) => ToDecimalMagnitude(value, false);

    // ---------------------------------------------------------------- generic conversions

    internal enum ConversionMode
    {
        Checked,
        Saturating,
        Truncating,
    }

    internal static bool IsSignedPrimitive<T>() =>
        typeof(T) == typeof(sbyte) || typeof(T) == typeof(short) || typeof(T) == typeof(int) ||
        typeof(T) == typeof(long) || typeof(T) == typeof(nint) || typeof(T) == typeof(Int128);

    internal static bool IsUnsignedPrimitive<T>() =>
        typeof(T) == typeof(byte) || typeof(T) == typeof(ushort) || typeof(T) == typeof(uint) ||
        typeof(T) == typeof(ulong) || typeof(T) == typeof(nuint) || typeof(T) == typeof(char) || typeof(T) == typeof(UInt128);

    internal static double ToDoubleExact<TOther>(TOther value)
    {
        if (typeof(TOther) == typeof(double))
        {
            return (double)(object)value!;
        }

        if (typeof(TOther) == typeof(float))
        {
            return (float)(object)value!;
        }

        return (double)(Half)(object)value!;
    }

    internal static bool IsBinaryFloat<TOther>() =>
        typeof(TOther) == typeof(double) || typeof(TOther) == typeof(float) || typeof(TOther) == typeof(Half);

    private static bool TryConvertFrom<TOther>(TOther value, ConversionMode mode, out UInt256 result)
        where TOther : INumberBase<TOther>
    {
        if (typeof(TOther) == typeof(UInt256))
        {
            result = (UInt256)(object)value;
            return true;
        }

        if (IsUnsignedPrimitive<TOther>())
        {
            result = UInt128.CreateTruncating(value);
            return true;
        }

        if (IsSignedPrimitive<TOther>())
        {
            Int128 signed = Int128.CreateTruncating(value);
            result = mode switch
            {
                ConversionMode.Checked => checked((UInt256)signed),
                ConversionMode.Saturating => Int128.IsNegative(signed) ? Zero : (UInt256)signed,
                _ => (UInt256)signed,
            };
            return true;
        }

        if (IsBinaryFloat<TOther>())
        {
            double d = ToDoubleExact(value);
            result = mode == ConversionMode.Checked ? checked((UInt256)d) : (UInt256)d;
            return true;
        }

        if (typeof(TOther) == typeof(decimal))
        {
            decimal m = (decimal)(object)value;
            result = mode == ConversionMode.Checked || m >= 0 ? (UInt256)m : Zero;
            return true;
        }

        if (typeof(TOther) == typeof(BigInteger))
        {
            BigInteger big = (BigInteger)(object)value;
            result = mode switch
            {
                ConversionMode.Checked => (UInt256)big,
                ConversionMode.Saturating => big.Sign < 0 ? Zero : big.GetBitLength() > 256 ? MaxValue : (UInt256)big,
                _ => FromBigIntegerBits(big),
            };
            return true;
        }

        if (typeof(TOther) == typeof(Int256))
        {
            Int256 signed = (Int256)(object)value;
            result = mode switch
            {
                ConversionMode.Checked => checked((UInt256)signed),
                ConversionMode.Saturating => Int256.IsNegative(signed) ? Zero : (UInt256)signed,
                _ => (UInt256)signed,
            };
            return true;
        }

        result = Zero;
        return false;
    }

    private static bool TryConvertTo<TOther>(UInt256 value, ConversionMode mode, [MaybeNullWhen(false)] out TOther result)
        where TOther : INumberBase<TOther>
    {
        if (IsUnsignedPrimitive<TOther>() || IsSignedPrimitive<TOther>())
        {
            result = mode switch
            {
                ConversionMode.Checked => value._upper != 0 ? throw new OverflowException() : TOther.CreateChecked(value._lower),
                ConversionMode.Saturating => TOther.CreateSaturating(value._upper != 0 ? UInt128.MaxValue : value._lower),
                _ => TOther.CreateTruncating(value._lower),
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
            decimal d = mode == ConversionMode.Checked || value <= DecimalMax ? (decimal)value : decimal.MaxValue;
            result = (TOther)(object)d;
            return true;
        }

        if (typeof(TOther) == typeof(BigInteger))
        {
            result = (TOther)(object)(BigInteger)value;
            return true;
        }

        if (typeof(TOther) == typeof(Int256))
        {
            Int256 signed = mode switch
            {
                ConversionMode.Checked => checked((Int256)value),
                ConversionMode.Saturating => value > (UInt256)Int256.MaxValue ? Int256.MaxValue : (Int256)value,
                _ => (Int256)value,
            };
            result = (TOther)(object)signed;
            return true;
        }

        result = default;
        return false;
    }

    static bool INumberBase<UInt256>.TryConvertFromChecked<TOther>(TOther value, out UInt256 result) =>
        TryConvertFrom(value, ConversionMode.Checked, out result);

    static bool INumberBase<UInt256>.TryConvertFromSaturating<TOther>(TOther value, out UInt256 result) =>
        TryConvertFrom(value, ConversionMode.Saturating, out result);

    static bool INumberBase<UInt256>.TryConvertFromTruncating<TOther>(TOther value, out UInt256 result) =>
        TryConvertFrom(value, ConversionMode.Truncating, out result);

    static bool INumberBase<UInt256>.TryConvertToChecked<TOther>(UInt256 value, [MaybeNullWhen(false)] out TOther result) =>
        TryConvertTo(value, ConversionMode.Checked, out result);

    static bool INumberBase<UInt256>.TryConvertToSaturating<TOther>(UInt256 value, [MaybeNullWhen(false)] out TOther result) =>
        TryConvertTo(value, ConversionMode.Saturating, out result);

    static bool INumberBase<UInt256>.TryConvertToTruncating<TOther>(UInt256 value, [MaybeNullWhen(false)] out TOther result) =>
        TryConvertTo(value, ConversionMode.Truncating, out result);

    /// <summary>Converts any supported number, throwing <see cref="OverflowException"/> when it is out of range.</summary>
    public static UInt256 CreateChecked<TOther>(TOther value) where TOther : INumberBase<TOther> => Create(value, ConversionMode.Checked);

    /// <summary>Converts any supported number, clamping to [<see cref="MinValue"/>, <see cref="MaxValue"/>].</summary>
    public static UInt256 CreateSaturating<TOther>(TOther value) where TOther : INumberBase<TOther> => Create(value, ConversionMode.Saturating);

    /// <summary>Converts any supported number, keeping the low 256 bits of an integer (floating-point values saturate, as for <see cref="UInt128"/>).</summary>
    public static UInt256 CreateTruncating<TOther>(TOther value) where TOther : INumberBase<TOther> => Create(value, ConversionMode.Truncating);

    private static UInt256 Create<TOther>(TOther value, ConversionMode mode) where TOther : INumberBase<TOther>
    {
        if (TryConvertFrom(value, mode, out UInt256 result))
        {
            return result;
        }

        bool converted = mode switch
        {
            ConversionMode.Checked => TOther.TryConvertToChecked(value, out result),
            ConversionMode.Saturating => TOther.TryConvertToSaturating(value, out result),
            _ => TOther.TryConvertToTruncating(value, out result),
        };
        return converted ? result : throw new NotSupportedException($"Conversion from {typeof(TOther)} to UInt256 is not supported.");
    }
}
