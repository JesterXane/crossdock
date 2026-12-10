using System.Diagnostics.CodeAnalysis;
using System.Globalization;
using System.Numerics;
using System.Text;
using ExponentType = int;

namespace Crossdock.Infrastructure.Types;

/// <summary>
/// An IEEE 754-2019 binary256 floating-point number (IEEE 754-2019, 3.6 and Table 3.5: precision p = 237 bits, emax = 262143,
/// 1 sign bit, 19 exponent bits, 236 trailing significand bits), CrossDB's <c>FLOAT256</c>. Implemented in software by
/// <see cref="BinaryFloatFormat"/>: every arithmetic operation is computed exactly and rounded once, so <c>+ − × ÷</c>,
/// square root, fused multiply-add and remainder are correctly rounded (IEEE 754-2019, 5.4.1), with subnormals, signed
/// zeros, infinities and NaNs as the standard specifies. Operators round to nearest, ties to even (4.3.1); the
/// <see cref="Add(Float256, Float256, MidpointRounding)"/> family takes any of the five rounding directions (4.3).
/// </summary>
/// <remarks>
/// <para>
/// It implements .NET's generic math like <see cref="double"/> and <see cref="Half"/> do
/// (<see href="https://learn.microsoft.com/en-us/dotnet/api/system.numerics.ibinaryfloatingpointieee754-1"/>), and mirrors their
/// documented semantics for equality (NaN equals NaN and −0 equals +0 in <see cref="Equals(Float256)"/>, as
/// <see href="https://learn.microsoft.com/en-us/dotnet/api/system.double.equals"/> describes; the operators are IEEE
/// comparisons, where NaN is unordered), <see cref="CompareTo(Float256)"/> (NaN sorts first), and conversions to integers,
/// which saturate as .NET 9 made floating-point to integer conversions do
/// (<see href="https://learn.microsoft.com/en-us/dotnet/core/compatibility/jit/9.0/fp-to-integer"/>).
/// </para>
/// <para>
/// Text is invariant and canonical (wiki CrossDB-Storage-Format, "Canonical text"): <c>NaN</c>, <c>Infinity</c>,
/// <c>-Infinity</c>, <c>-0</c>, or the shortest decimal that reads back to the same value, in scientific notation
/// <c>d.ddde±x</c> when the exponent is below −5 or above 20. Format strings other than null or empty are rejected and
/// the <see cref="IFormatProvider"/> and <see cref="NumberStyles"/> arguments are ignored: the text never depends on a culture.
/// </para>
/// </remarks>
public readonly struct Float256 : IBinaryFloatingPointIeee754<Float256>, IMinMaxValue<Float256>
{
    private const int MaxRoundingDigits = 71; // ⌊(p − 1) × log10 2⌋, as double's limit of 15 is for p = 53.
    private const int SignificandByteCount = 32;
    private const int ExponentByteCount = sizeof(ExponentType);

    private readonly UInt128 _lower;
    private readonly UInt128 _upper;

    private Float256(UInt128 upper, UInt128 lower)
    {
        _upper = upper;
        _lower = lower;
    }

    private static BinaryFloatFormat F => BinaryFloatFormat.Binary256;

    private BigInteger Big => ((BigInteger)_upper << 128) | _lower;

    private static Float256 Of(BigInteger bits) => new((UInt128)(bits >> 128), (UInt128)(bits & UInt128.MaxValue));

    /// <summary>
    /// The value whose IEEE 754 binary256 encoding has <paramref name="upper"/> as its high 128 bits (sign, exponent and the
    /// top 108 trailing significand bits) and <paramref name="lower"/> as its low 128 bits. Every pattern is kept, NaN payloads included.
    /// </summary>
    public static Float256 FromBits(UInt128 upper, UInt128 lower) => new(upper, lower);

    /// <summary>The high 128 bits of the IEEE 754 binary256 encoding.</summary>
    public UInt128 UpperBits => _upper;

    /// <summary>The low 128 bits of the IEEE 754 binary256 encoding.</summary>
    public UInt128 LowerBits => _lower;

    // ---- Constants -------------------------------------------------------------------------------------------------

    /// <summary>The smallest positive value, the least subnormal 2^−262378 (as <see cref="double.Epsilon"/> is double's least subnormal).</summary>
    public static Float256 Epsilon => Of(BigInteger.One);

    public static Float256 MaxValue => Of(F.MaxFinite);

    public static Float256 MinValue => Of(F.MaxFinite | F.SignBit);

    /// <summary>The default NaN: positive, quiet, with only the quiet bit of the trailing significand set (IEEE 754-2019, 6.2.1).</summary>
    public static Float256 NaN => Of(F.DefaultNaN);

    public static Float256 NegativeInfinity => Of(F.NegativeInfinity);

    public static Float256 PositiveInfinity => Of(F.PositiveInfinity);

    public static Float256 NegativeZero => Of(F.SignBit);

    public static Float256 Zero => default;

    public static Float256 One => Of(F.One);

    public static Float256 NegativeOne => Of(F.One | F.SignBit);

    /// <summary>π correctly rounded to binary256.</summary>
    public static Float256 Pi { get; } = Of(BinaryFloatMath.Pi(F));

    /// <summary>e correctly rounded to binary256.</summary>
    public static Float256 E { get; } = Of(BinaryFloatMath.E(F));

    /// <summary>τ = 2π correctly rounded to binary256.</summary>
    public static Float256 Tau { get; } = Of(BinaryFloatMath.Tau(F));

    /// <summary>The value with every bit set (a negative NaN), as <c>double</c>'s <c>IBinaryNumber.AllBitsSet</c>.</summary>
    public static Float256 AllBitsSet => Of(F.AllBits);

    public static int Radix => 2;

    static Float256 IAdditiveIdentity<Float256, Float256>.AdditiveIdentity => Zero;

    static Float256 IMultiplicativeIdentity<Float256, Float256>.MultiplicativeIdentity => One;

    // ---- Arithmetic --------------------------------------------------------------------------------------------------

    /// <summary>left + right, correctly rounded in <paramref name="mode"/> (see <see cref="BinaryFloatFormat"/> for the mapping to IEEE 754-2019 rounding directions).</summary>
    public static Float256 Add(Float256 left, Float256 right, MidpointRounding mode) => Of(F.Add(left.Big, right.Big, mode));

    /// <summary>left − right, correctly rounded in <paramref name="mode"/>.</summary>
    public static Float256 Subtract(Float256 left, Float256 right, MidpointRounding mode) => Of(F.Subtract(left.Big, right.Big, mode));

    /// <summary>left × right, correctly rounded in <paramref name="mode"/>.</summary>
    public static Float256 Multiply(Float256 left, Float256 right, MidpointRounding mode) => Of(F.Multiply(left.Big, right.Big, mode));

    /// <summary>left ÷ right, correctly rounded in <paramref name="mode"/>.</summary>
    public static Float256 Divide(Float256 left, Float256 right, MidpointRounding mode) => Of(F.Divide(left.Big, right.Big, mode));

    /// <summary>√x, correctly rounded in <paramref name="mode"/>.</summary>
    public static Float256 Sqrt(Float256 x, MidpointRounding mode) => Of(F.SquareRoot(x.Big, mode));

    /// <summary>(left × right) + addend computed exactly and rounded once in <paramref name="mode"/> (IEEE 754-2019 fusedMultiplyAdd).</summary>
    public static Float256 FusedMultiplyAdd(Float256 left, Float256 right, Float256 addend, MidpointRounding mode) =>
        Of(F.FusedMultiplyAdd(left.Big, right.Big, addend.Big, mode));

    public static Float256 operator +(Float256 left, Float256 right) => Add(left, right, MidpointRounding.ToEven);

    public static Float256 operator -(Float256 left, Float256 right) => Subtract(left, right, MidpointRounding.ToEven);

    public static Float256 operator *(Float256 left, Float256 right) => Multiply(left, right, MidpointRounding.ToEven);

    public static Float256 operator /(Float256 left, Float256 right) => Divide(left, right, MidpointRounding.ToEven);

    /// <summary>The truncated remainder, with the sign of <paramref name="left"/>, exactly as <c>%</c> on <see cref="double"/> (C's fmod).</summary>
    public static Float256 operator %(Float256 left, Float256 right) => Of(F.TruncatedRemainder(left.Big, right.Big));

    /// <summary>Flips the sign bit only (IEEE 754-2019 negate, 5.5.1), NaNs included.</summary>
    public static Float256 operator -(Float256 value) => Of(F.Negate(value.Big));

    public static Float256 operator +(Float256 value) => value;

    public static Float256 operator ++(Float256 value) => value + One;

    public static Float256 operator --(Float256 value) => value - One;

    public static Float256 operator &(Float256 left, Float256 right) => Of(left.Big & right.Big);

    public static Float256 operator |(Float256 left, Float256 right) => Of(left.Big | right.Big);

    public static Float256 operator ^(Float256 left, Float256 right) => Of(left.Big ^ right.Big);

    public static Float256 operator ~(Float256 value) => Of(~value.Big & F.AllBits);

    /// <summary>√x, correctly rounded to nearest, ties to even.</summary>
    public static Float256 Sqrt(Float256 x) => Sqrt(x, MidpointRounding.ToEven);

    /// <summary>(left × right) + addend, rounded once to nearest, ties to even.</summary>
    public static Float256 FusedMultiplyAdd(Float256 left, Float256 right, Float256 addend) =>
        FusedMultiplyAdd(left, right, addend, MidpointRounding.ToEven);

    /// <summary>IEEE 754-2019 remainder (5.3.1): left − right × n, n the integer nearest left ÷ right, ties to even. Exact.</summary>
    public static Float256 Ieee754Remainder(Float256 left, Float256 right) => Of(F.Remainder(left.Big, right.Big));

    /// <summary>x × 2^n, correctly rounded (IEEE 754-2019 scaleB, 5.3.3).</summary>
    public static Float256 ScaleB(Float256 x, int n) => Of(F.ScaleB(x.Big, n, MidpointRounding.ToEven));

    /// <summary>
    /// The exponent of x's leading bit (IEEE 754-2019 logB); for zero <see cref="int.MinValue"/> and for NaN or infinity
    /// <see cref="int.MaxValue"/>, the values <see cref="Math.ILogB(double)"/> returns.
    /// </summary>
    public static int ILogB(Float256 x)
    {
        if (IsNaN(x) || IsInfinity(x))
        {
            return int.MaxValue;
        }

        return IsZero(x) ? int.MinValue : (int)F.LogB(x.Big);
    }

    /// <summary>The next value toward +∞ (as <see cref="Math.BitIncrement(double)"/>: a NaN is returned unchanged, −∞ gives <see cref="MinValue"/>).</summary>
    public static Float256 BitIncrement(Float256 x) => IsNaN(x) ? x : Of(F.NextUp(x.Big));

    /// <summary>The next value toward −∞ (as <see cref="Math.BitDecrement(double)"/>: a NaN is returned unchanged, +∞ gives <see cref="MaxValue"/>).</summary>
    public static Float256 BitDecrement(Float256 x) => IsNaN(x) ? x : Of(F.NextDown(x.Big));

    /// <summary>1 ÷ x, correctly rounded (an exact reciprocal, not an estimate).</summary>
    public static Float256 ReciprocalEstimate(Float256 x) => One / x;

    /// <summary>1 ÷ √x, correctly rounded (not an estimate).</summary>
    public static Float256 ReciprocalSqrtEstimate(Float256 x) => Of(BinaryFloatMath.ReciprocalSqrt(F, x.Big));

    // ---- Rounding to integers -----------------------------------------------------------------------------------------

    public static Float256 Round(Float256 x) => Round(x, MidpointRounding.ToEven);

    /// <summary>The integral value nearest x in <paramref name="mode"/> (IEEE 754-2019 roundToIntegral, 5.3.1); a zero result keeps x's sign.</summary>
    public static Float256 Round(Float256 x, MidpointRounding mode) => Of(F.RoundToIntegral(x.Big, mode));

    public static Float256 Round(Float256 x, int digits) => Round(x, digits, MidpointRounding.ToEven);

    /// <summary>
    /// x rounded to <paramref name="digits"/> decimal fraction digits in <paramref name="mode"/>, computed exactly, then the
    /// decimal result correctly rounded to binary256. <paramref name="digits"/> runs from 0 to 71 (⌊236 × log10 2⌋; double
    /// allows 0 to 15, its ⌊52 × log10 2⌋).
    /// </summary>
    public static Float256 Round(Float256 x, int digits, MidpointRounding mode)
    {
        ArgumentOutOfRangeException.ThrowIfNegative(digits);
        ArgumentOutOfRangeException.ThrowIfGreaterThan(digits, MaxRoundingDigits);
        BinaryFloatFormat.CheckMode(mode);
        FloatParts p = F.Unpack(x.Big);
        if (p.Class != FloatClass.Finite || p.Exponent >= 0)
        {
            return IsNaN(x) ? Of(F.Quiet(x.Big)) : x;
        }

        BigInteger power = BigInteger.Pow(10, digits);
        BigInteger n = BinaryFloatFormat.ShiftRightRounded(p.Significand * power, -p.Exponent, p.Negative, false, mode);
        return Of(n.IsZero ? F.Zero(p.Negative) : F.RoundRational(p.Negative, n, power, 0, MidpointRounding.ToEven));
    }

    public static Float256 Ceiling(Float256 x) => Round(x, MidpointRounding.ToPositiveInfinity);

    public static Float256 Floor(Float256 x) => Round(x, MidpointRounding.ToNegativeInfinity);

    public static Float256 Truncate(Float256 x) => Round(x, MidpointRounding.ToZero);

    // ---- Classification ----------------------------------------------------------------------------------------------

    public static bool IsNaN(Float256 value) => F.IsNaN(value.Big);

    /// <summary>Whether <paramref name="value"/> is a signaling NaN (IEEE 754-2019, 6.2.1: quiet bit clear).</summary>
    public static bool IsSignalingNaN(Float256 value) => F.IsSignalingNaN(value.Big);

    public static bool IsInfinity(Float256 value) => F.IsInfinity(value.Big);

    public static bool IsPositiveInfinity(Float256 value) => value.Big == F.PositiveInfinity;

    public static bool IsNegativeInfinity(Float256 value) => value.Big == F.NegativeInfinity;

    public static bool IsFinite(Float256 value) => F.IsFinite(value.Big);

    public static bool IsNormal(Float256 value) => F.IsNormal(value.Big);

    public static bool IsSubnormal(Float256 value) => F.IsSubnormal(value.Big);

    public static bool IsZero(Float256 value) => F.IsZero(value.Big);

    /// <summary>Whether the sign bit is set (true for −0 and for a NaN with its sign bit set, as <see cref="double.IsNegative(double)"/>).</summary>
    public static bool IsNegative(Float256 value) => F.IsNegative(value.Big);

    /// <summary>Whether the sign bit is clear.</summary>
    public static bool IsPositive(Float256 value) => !IsNegative(value);

    public static bool IsInteger(Float256 value) => F.IsInteger(value.Big);

    public static bool IsEvenInteger(Float256 value) => IsInteger(value) && IntegerIsEven(value);

    public static bool IsOddInteger(Float256 value) => IsInteger(value) && !IntegerIsEven(value);

    private static bool IntegerIsEven(Float256 value)
    {
        FloatParts p = F.Unpack(value.Big);
        if (p.IsZero || p.Exponent > 0)
        {
            return true;
        }

        return ((p.Significand >> (int)-p.Exponent) & 1).IsZero;
    }

    /// <summary>Whether value is an exact positive power of two, as <c>double.IsPow2</c>.</summary>
    public static bool IsPow2(Float256 value)
    {
        BigInteger bits = value.Big;
        if (F.IsNegative(bits) || F.IsZero(bits) || !F.IsFinite(bits))
        {
            return false;
        }

        BigInteger fraction = F.Fraction(bits);
        return F.BiasedExponent(bits) == 0 ? BigInteger.PopCount(fraction) == 1 : fraction.IsZero;
    }

    /// <summary>Always true: binary formats have one encoding per value (IEEE 754-2019, 3.5.1 applies to decimal formats only).</summary>
    public static bool IsCanonical(Float256 value) => true;

    public static bool IsComplexNumber(Float256 value) => false;

    public static bool IsImaginaryNumber(Float256 value) => false;

    public static bool IsRealNumber(Float256 value) => !IsNaN(value);

    // ---- Sign and magnitude -------------------------------------------------------------------------------------------

    /// <summary>Clears the sign bit (IEEE 754-2019 abs, 5.5.1).</summary>
    public static Float256 Abs(Float256 value) => Of(F.Abs(value.Big));

    /// <summary>value with the sign of <paramref name="sign"/> (IEEE 754-2019 copySign, 5.5.1).</summary>
    public static Float256 CopySign(Float256 value, Float256 sign) =>
        Of(F.Abs(value.Big) | (sign.Big & F.SignBit));

    /// <summary>−1, 0 or 1; throws <see cref="ArithmeticException"/> for NaN, as <see cref="Math.Sign(double)"/>.</summary>
    public static int Sign(Float256 value)
    {
        if (IsNaN(value))
        {
            throw new ArithmeticException("Function does not accept floating point Not-a-Number values.");
        }

        return IsZero(value) ? 0 : IsNegative(value) ? -1 : 1;
    }

    /// <summary>The larger value; a NaN operand gives NaN and +0 is larger than −0, as <see cref="Math.Max(double, double)"/>.</summary>
    public static Float256 Max(Float256 x, Float256 y)
    {
        if (x != y)
        {
            return IsNaN(x) ? x : y < x ? x : y;
        }

        return IsNegative(y) ? x : y;
    }

    /// <summary>The smaller value; a NaN operand gives NaN and −0 is smaller than +0, as <see cref="Math.Min(double, double)"/>.</summary>
    public static Float256 Min(Float256 x, Float256 y)
    {
        if (x != y && !IsNaN(x))
        {
            return x < y ? x : y;
        }

        return IsNegative(x) ? x : y;
    }

    /// <summary>The larger value, ignoring a NaN operand (IEEE 754-2019 maximumNumber, 9.6).</summary>
    public static Float256 MaxNumber(Float256 x, Float256 y)
    {
        if (x != y)
        {
            return IsNaN(y) ? x : y < x ? x : y;
        }

        return IsNegative(y) ? x : y;
    }

    /// <summary>The smaller value, ignoring a NaN operand (IEEE 754-2019 minimumNumber, 9.6).</summary>
    public static Float256 MinNumber(Float256 x, Float256 y)
    {
        if (x != y)
        {
            return IsNaN(y) ? x : x < y ? x : y;
        }

        return IsNegative(x) ? x : y;
    }

    public static Float256 MaxMagnitude(Float256 x, Float256 y)
    {
        Float256 ax = Abs(x);
        Float256 ay = Abs(y);
        if (ax > ay || IsNaN(ax))
        {
            return x;
        }

        if (ax == ay)
        {
            return IsNegative(x) ? y : x;
        }

        return y;
    }

    public static Float256 MaxMagnitudeNumber(Float256 x, Float256 y)
    {
        Float256 ax = Abs(x);
        Float256 ay = Abs(y);
        if (ax > ay || IsNaN(ay))
        {
            return x;
        }

        if (ax == ay)
        {
            return IsNegative(x) ? y : x;
        }

        return y;
    }

    public static Float256 MinMagnitude(Float256 x, Float256 y)
    {
        Float256 ax = Abs(x);
        Float256 ay = Abs(y);
        if (ax < ay || IsNaN(ax))
        {
            return x;
        }

        if (ax == ay)
        {
            return IsNegative(x) ? x : y;
        }

        return y;
    }

    public static Float256 MinMagnitudeNumber(Float256 x, Float256 y)
    {
        Float256 ax = Abs(x);
        Float256 ay = Abs(y);
        if (ax < ay || IsNaN(ay))
        {
            return x;
        }

        if (ax == ay)
        {
            return IsNegative(x) ? x : y;
        }

        return y;
    }

    /// <summary>value limited to [min, max]; throws <see cref="ArgumentException"/> when min &gt; max, as <see cref="Math.Clamp(double, double, double)"/>.</summary>
    public static Float256 Clamp(Float256 value, Float256 min, Float256 max)
    {
        if (min > max)
        {
            throw new ArgumentException($"'{min}' cannot be greater than {max}.");
        }

        return value < min ? min : value > max ? max : value;
    }

    // ---- Elementary functions (BinaryFloatMath) -------------------------------------------------------------------

    public static Float256 Exp(Float256 x) => Of(BinaryFloatMath.Exp(F, x.Big));

    public static Float256 Exp2(Float256 x) => Of(BinaryFloatMath.Exp2(F, x.Big));

    public static Float256 Exp10(Float256 x) => Of(BinaryFloatMath.Exp10(F, x.Big));

    public static Float256 ExpM1(Float256 x) => Of(BinaryFloatMath.ExpM1(F, x.Big));

    public static Float256 Exp2M1(Float256 x) => Of(BinaryFloatMath.Exp2M1(F, x.Big));

    public static Float256 Exp10M1(Float256 x) => Of(BinaryFloatMath.Exp10M1(F, x.Big));

    public static Float256 Log(Float256 x) => Of(BinaryFloatMath.Log(F, x.Big));

    public static Float256 Log(Float256 x, Float256 newBase) => Of(BinaryFloatMath.Log(F, x.Big, newBase.Big));

    public static Float256 Log2(Float256 value) => Of(BinaryFloatMath.Log2(F, value.Big));

    public static Float256 Log10(Float256 x) => Of(BinaryFloatMath.Log10(F, x.Big));

    public static Float256 LogP1(Float256 x) => Of(BinaryFloatMath.LogP1(F, x.Big));

    public static Float256 Log2P1(Float256 x) => Of(BinaryFloatMath.Log2P1(F, x.Big));

    public static Float256 Log10P1(Float256 x) => Of(BinaryFloatMath.Log10P1(F, x.Big));

    public static Float256 Pow(Float256 x, Float256 y) => Of(BinaryFloatMath.Pow(F, x.Big, y.Big));

    public static Float256 Cbrt(Float256 x) => Of(BinaryFloatMath.Cbrt(F, x.Big));

    public static Float256 RootN(Float256 x, int n) => Of(BinaryFloatMath.RootN(F, x.Big, n));

    public static Float256 Hypot(Float256 x, Float256 y) => Of(BinaryFloatMath.Hypot(F, x.Big, y.Big));

    public static Float256 Sin(Float256 x) => Of(BinaryFloatMath.Sin(F, x.Big));

    public static Float256 Cos(Float256 x) => Of(BinaryFloatMath.Cos(F, x.Big));

    public static Float256 Tan(Float256 x) => Of(BinaryFloatMath.Tan(F, x.Big));

    public static (Float256 Sin, Float256 Cos) SinCos(Float256 x) => (Sin(x), Cos(x));

    public static Float256 SinPi(Float256 x) => Of(BinaryFloatMath.SinPi(F, x.Big));

    public static Float256 CosPi(Float256 x) => Of(BinaryFloatMath.CosPi(F, x.Big));

    public static Float256 TanPi(Float256 x) => Of(BinaryFloatMath.TanPi(F, x.Big));

    public static (Float256 SinPi, Float256 CosPi) SinCosPi(Float256 x) => (SinPi(x), CosPi(x));

    public static Float256 Asin(Float256 x) => Of(BinaryFloatMath.Asin(F, x.Big));

    public static Float256 Acos(Float256 x) => Of(BinaryFloatMath.Acos(F, x.Big));

    public static Float256 Atan(Float256 x) => Of(BinaryFloatMath.Atan(F, x.Big));

    public static Float256 AsinPi(Float256 x) => Of(BinaryFloatMath.AsinPi(F, x.Big));

    public static Float256 AcosPi(Float256 x) => Of(BinaryFloatMath.AcosPi(F, x.Big));

    public static Float256 AtanPi(Float256 x) => Of(BinaryFloatMath.AtanPi(F, x.Big));

    public static Float256 Atan2(Float256 y, Float256 x) => Of(BinaryFloatMath.Atan2(F, y.Big, x.Big));

    public static Float256 Atan2Pi(Float256 y, Float256 x) => Of(BinaryFloatMath.Atan2Pi(F, y.Big, x.Big));

    public static Float256 Sinh(Float256 x) => Of(BinaryFloatMath.Sinh(F, x.Big));

    public static Float256 Cosh(Float256 x) => Of(BinaryFloatMath.Cosh(F, x.Big));

    public static Float256 Tanh(Float256 x) => Of(BinaryFloatMath.Tanh(F, x.Big));

    public static Float256 Asinh(Float256 x) => Of(BinaryFloatMath.Asinh(F, x.Big));

    public static Float256 Acosh(Float256 x) => Of(BinaryFloatMath.Acosh(F, x.Big));

    public static Float256 Atanh(Float256 x) => Of(BinaryFloatMath.Atanh(F, x.Big));

    public static Float256 DegreesToRadians(Float256 degrees) => Of(BinaryFloatMath.DegreesToRadians(F, degrees.Big));

    public static Float256 RadiansToDegrees(Float256 radians) => Of(BinaryFloatMath.RadiansToDegrees(F, radians.Big));

    /// <summary>value1 + (value2 − value1) × amount, as the default <c>IFloatingPointIeee754.Lerp</c> computes it: value1 × (1 − amount) + value2 × amount.</summary>
    public static Float256 Lerp(Float256 value1, Float256 value2, Float256 amount) => (value1 * (One - amount)) + (value2 * amount);

    // ---- Comparison and equality -------------------------------------------------------------------------------------

    /// <summary>IEEE equality: false when either is NaN; −0 equals +0.</summary>
    public static bool operator ==(Float256 left, Float256 right) => F.Compare(left.Big, right.Big) == 0;

    public static bool operator !=(Float256 left, Float256 right) => !(left == right);

    public static bool operator <(Float256 left, Float256 right) => F.Compare(left.Big, right.Big) < 0;

    public static bool operator >(Float256 left, Float256 right) => F.Compare(left.Big, right.Big) > 0;

    public static bool operator <=(Float256 left, Float256 right) => F.Compare(left.Big, right.Big) <= 0;

    public static bool operator >=(Float256 left, Float256 right) => F.Compare(left.Big, right.Big) >= 0;

    /// <summary>Numeric equality, except that NaN equals NaN, as <see cref="double.Equals(double)"/>.</summary>
    public bool Equals(Float256 other) => this == other || (IsNaN(this) && IsNaN(other));

    public override bool Equals([NotNullWhen(true)] object? obj) => obj is Float256 other && Equals(other);

    /// <summary>Consistent with <see cref="Equals(Float256)"/>: every NaN hashes alike, and so do −0 and +0.</summary>
    public override int GetHashCode()
    {
        if (IsNaN(this))
        {
            return int.MinValue;
        }

        return IsZero(this) ? 0 : Big.GetHashCode();
    }

    /// <summary>Orders NaN first, then numerically, with −0 equal to +0, as <see cref="double.CompareTo(double)"/>.</summary>
    public int CompareTo(Float256 other)
    {
        int? c = F.Compare(Big, other.Big);
        if (c is int order)
        {
            return order;
        }

        return IsNaN(this) ? (IsNaN(other) ? 0 : -1) : 1;
    }

    public int CompareTo(object? obj)
    {
        if (obj is null)
        {
            return 1;
        }

        if (obj is Float256 other)
        {
            return CompareTo(other);
        }

        throw new ArgumentException("Object must be of type Float256.", nameof(obj));
    }

    // ---- Text ----------------------------------------------------------------------------------------------------------

    /// <summary>The canonical text.</summary>
    public override string ToString() => BinaryFloatText.Format(F, Big);

    /// <summary>The canonical text; <paramref name="format"/> must be null or empty and <paramref name="formatProvider"/> is ignored.</summary>
    public string ToString(string? format, IFormatProvider? formatProvider)
    {
        CheckFormat(format);
        return ToString();
    }

    /// <summary>
    /// The hexadecimal-significand text of IEEE 754-2019, 5.12.3 (<c>0x1.8p+1</c> for 3), which shows every bit; a NaN is
    /// written <c>[-]NaN(0xpayload)</c> or <c>[-]sNaN(0xpayload)</c>, the default NaN <c>NaN</c>.
    /// </summary>
    public string ToHexString() => BinaryFloatText.FormatHex(F, Big);

    public bool TryFormat(Span<char> destination, out int charsWritten, ReadOnlySpan<char> format, IFormatProvider? provider)
    {
        CheckFormat(format);
        string text = ToString();
        if (text.TryCopyTo(destination))
        {
            charsWritten = text.Length;
            return true;
        }

        charsWritten = 0;
        return false;
    }

    public bool TryFormat(Span<byte> utf8Destination, out int bytesWritten, ReadOnlySpan<char> format, IFormatProvider? provider)
    {
        CheckFormat(format);
        string text = ToString();
        if (text.Length > utf8Destination.Length)
        {
            bytesWritten = 0;
            return false;
        }

        bytesWritten = Encoding.ASCII.GetBytes(text, utf8Destination);
        return true;
    }

    private static void CheckFormat(ReadOnlySpan<char> format)
    {
        if (!format.IsEmpty)
        {
            throw new FormatException("Float256 has one canonical text; use a null or empty format string.");
        }
    }

    public static Float256 Parse(string s) => Parse(s.AsSpan(), null);

    public static Float256 Parse(string s, IFormatProvider? provider) => Parse(s.AsSpan(), provider);

    public static Float256 Parse(string s, NumberStyles style, IFormatProvider? provider) => Parse(s.AsSpan(), provider);

    public static Float256 Parse(ReadOnlySpan<char> s, IFormatProvider? provider) =>
        TryParse(s, provider, out Float256 result) ? result : throw new FormatException("Not a FLOAT256 text.");

    public static Float256 Parse(ReadOnlySpan<char> s, NumberStyles style, IFormatProvider? provider) => Parse(s, provider);

    public static Float256 Parse(ReadOnlySpan<byte> utf8Text, IFormatProvider? provider) =>
        TryParse(utf8Text, provider, out Float256 result) ? result : throw new FormatException("Not a FLOAT256 text.");

    public static Float256 Parse(ReadOnlySpan<byte> utf8Text, NumberStyles style, IFormatProvider? provider) => Parse(utf8Text, provider);

    /// <summary>
    /// Parses <c>NaN</c>, <c>Infinity</c>, <c>-Infinity</c>, a decimal number (an optional <c>-</c> or <c>+</c>, digits, an optional fraction and
    /// exponent, CrossQL's numeric literal) or the hexadecimal forms of <see cref="ToHexString"/> (a number may also start with <c>+</c>), correctly rounded to
    /// nearest, ties to even. Out-of-range values give infinity or zero, as IEEE 754-2019 conversion does.
    /// </summary>
    public static bool TryParse([NotNullWhen(true)] string? s, IFormatProvider? provider, out Float256 result) =>
        TryParse(s.AsSpan(), provider, out result);

    public static bool TryParse([NotNullWhen(true)] string? s, out Float256 result) => TryParse(s.AsSpan(), null, out result);

    public static bool TryParse([NotNullWhen(true)] string? s, NumberStyles style, IFormatProvider? provider, out Float256 result) =>
        TryParse(s.AsSpan(), provider, out result);

    public static bool TryParse(ReadOnlySpan<char> s, IFormatProvider? provider, out Float256 result)
    {
        bool ok = BinaryFloatText.TryParse(F, s, MidpointRounding.ToEven, out BigInteger bits);
        result = ok ? Of(bits) : default;
        return ok;
    }

    public static bool TryParse(ReadOnlySpan<char> s, out Float256 result) => TryParse(s, null, out result);

    public static bool TryParse(ReadOnlySpan<char> s, NumberStyles style, IFormatProvider? provider, out Float256 result) =>
        TryParse(s, provider, out result);

    public static bool TryParse(ReadOnlySpan<byte> utf8Text, IFormatProvider? provider, out Float256 result)
    {
        bool ok = BinaryFloatText.TryParse(F, utf8Text, MidpointRounding.ToEven, out BigInteger bits);
        result = ok ? Of(bits) : default;
        return ok;
    }

    public static bool TryParse(ReadOnlySpan<byte> utf8Text, NumberStyles style, IFormatProvider? provider, out Float256 result) =>
        TryParse(utf8Text, provider, out result);

    // ---- IFloatingPoint exponent and significand ------------------------------------------------------------------------

    // As double does: the exponent is the biased exponent minus the bias, the significand the trailing significand with
    // the implicit bit added when the biased exponent is not zero.
    private ExponentType UnbiasedExponent => (ExponentType)(F.BiasedExponent(Big) - F.Bias);

    private BigInteger Significand
    {
        get
        {
            BigInteger fraction = F.Fraction(Big);
            return F.BiasedExponent(Big) != 0 ? fraction | (BigInteger.One << F.FractionBits) : fraction;
        }
    }

    public int GetExponentByteCount() => ExponentByteCount;

    public int GetExponentShortestBitLength()
    {
        ExponentType exponent = UnbiasedExponent;
        return exponent >= 0
            ? (ExponentByteCount * 8) - (int)ExponentType.LeadingZeroCount(exponent)
            : (ExponentByteCount * 8) + 1 - (int)ExponentType.LeadingZeroCount((ExponentType)~exponent);
    }

    public int GetSignificandBitLength() => F.Precision;

    public int GetSignificandByteCount() => SignificandByteCount;

    public bool TryWriteExponentBigEndian(Span<byte> destination, out int bytesWritten) =>
        ((IBinaryInteger<ExponentType>)UnbiasedExponent).TryWriteBigEndian(destination, out bytesWritten);

    public bool TryWriteExponentLittleEndian(Span<byte> destination, out int bytesWritten) =>
        ((IBinaryInteger<ExponentType>)UnbiasedExponent).TryWriteLittleEndian(destination, out bytesWritten);

    public bool TryWriteSignificandBigEndian(Span<byte> destination, out int bytesWritten) =>
        WriteUnsigned(Significand, destination, bigEndian: true, out bytesWritten);

    public bool TryWriteSignificandLittleEndian(Span<byte> destination, out int bytesWritten) =>
        WriteUnsigned(Significand, destination, bigEndian: false, out bytesWritten);

    private static bool WriteUnsigned(BigInteger value, Span<byte> destination, bool bigEndian, out int bytesWritten)
    {
        if (destination.Length < SignificandByteCount)
        {
            bytesWritten = 0;
            return false;
        }

        Span<byte> target = destination[..SignificandByteCount];
        target.Clear();
        value.TryWriteBytes(target, out _, isUnsigned: true, isBigEndian: false);
        if (bigEndian)
        {
            target.Reverse();
        }

        bytesWritten = SignificandByteCount;
        return true;
    }

    // ---- Conversions -----------------------------------------------------------------------------------------------------

    private static Float256 FromInteger(BigInteger value) => Of(F.FromInteger(value, MidpointRounding.ToEven));

    private static Float256 FromFormat(BinaryFloatFormat source, BigInteger bits) => Of(F.ConvertFrom(source, bits, MidpointRounding.ToEven));

    private BigInteger ToFormat(BinaryFloatFormat target) => target.ConvertFrom(F, Big, MidpointRounding.ToEven);

    /// <summary>Exact: every binary16 value is a binary256 value. A NaN keeps its sign and payload bits.</summary>
    public static implicit operator Float256(Half value) => FromFormat(BinaryFloatFormat.Binary16, BitConverter.HalfToUInt16Bits(value));

    /// <summary>Exact: every binary32 value is a binary256 value.</summary>
    public static implicit operator Float256(float value) => FromFormat(BinaryFloatFormat.Binary32, BitConverter.SingleToUInt32Bits(value));

    /// <summary>Exact: every binary64 value is a binary256 value.</summary>
    public static implicit operator Float256(double value) => FromFormat(BinaryFloatFormat.Binary64, BitConverter.DoubleToUInt64Bits(value));

    public static implicit operator Float256(sbyte value) => FromInteger(value);

    public static implicit operator Float256(byte value) => FromInteger(value);

    public static implicit operator Float256(short value) => FromInteger(value);

    public static implicit operator Float256(ushort value) => FromInteger(value);

    public static implicit operator Float256(char value) => FromInteger(value);

    public static implicit operator Float256(int value) => FromInteger(value);

    public static implicit operator Float256(uint value) => FromInteger(value);

    public static implicit operator Float256(long value) => FromInteger(value);

    public static implicit operator Float256(ulong value) => FromInteger(value);

    public static implicit operator Float256(nint value) => FromInteger(value);

    public static implicit operator Float256(nuint value) => FromInteger(value);

    /// <summary>Exact: a 128-bit integer needs at most 128 of the 237 significand bits.</summary>
    public static implicit operator Float256(Int128 value) => FromInteger(value);

    /// <summary>Exact.</summary>
    public static implicit operator Float256(UInt128 value) => FromInteger(value);

    /// <summary>Exact: every binary128 value is a binary256 value. A NaN keeps its sign and payload bits.</summary>
    public static implicit operator Float256(Float128 value) => FromFormat(BinaryFloatFormat.Binary128, value.ToBits());

    /// <summary>Rounded to nearest, ties to even; overflows to infinity.</summary>
    public static explicit operator Float128(Float256 value) => Float128.FromBits((UInt128)value.ToFormat(BinaryFloatFormat.Binary128));

    /// <summary>Rounded to nearest, ties to even; overflows to infinity.</summary>
    public static explicit operator Float256(BigInteger value) => FromInteger(value);

    /// <summary>The decimal's exact value, correctly rounded to nearest, ties to even.</summary>
    public static explicit operator Float256(decimal value) => Of(DecimalConversion.ToBinary(F, value));

    /// <summary>Rounded to nearest, ties to even; overflows to infinity.</summary>
    public static explicit operator Half(Float256 value) => BitConverter.UInt16BitsToHalf((ushort)value.ToFormat(BinaryFloatFormat.Binary16));

    /// <summary>Rounded to nearest, ties to even; overflows to infinity.</summary>
    public static explicit operator float(Float256 value) => BitConverter.UInt32BitsToSingle((uint)value.ToFormat(BinaryFloatFormat.Binary32));

    /// <summary>Rounded to nearest, ties to even; overflows to infinity.</summary>
    public static explicit operator double(Float256 value) => BitConverter.UInt64BitsToDouble((ulong)value.ToFormat(BinaryFloatFormat.Binary64));

    /// <summary>
    /// The nearest <see cref="decimal"/> (ties to even) at the largest scale (0 to 28) whose coefficient fits in 96 bits,
    /// with trailing fraction zeros removed. Throws <see cref="OverflowException"/> for NaN, infinities and values outside
    /// <see cref="decimal"/>'s range (<see href="https://learn.microsoft.com/en-us/dotnet/api/system.decimal"/>).
    /// </summary>
    public static explicit operator decimal(Float256 value) => DecimalConversion.FromBinary(F, value.Big);

    /// <summary>The integer part; throws <see cref="OverflowException"/> for NaN and infinities.</summary>
    public static explicit operator BigInteger(Float256 value) => F.Truncate(value.Big);

    public static explicit operator sbyte(Float256 value) => (sbyte)value.Saturate(sbyte.MinValue, sbyte.MaxValue);

    public static explicit operator byte(Float256 value) => (byte)value.Saturate(byte.MinValue, byte.MaxValue);

    public static explicit operator short(Float256 value) => (short)value.Saturate(short.MinValue, short.MaxValue);

    public static explicit operator ushort(Float256 value) => (ushort)value.Saturate(ushort.MinValue, ushort.MaxValue);

    public static explicit operator char(Float256 value) => (char)value.Saturate(char.MinValue, char.MaxValue);

    public static explicit operator int(Float256 value) => (int)value.Saturate(int.MinValue, int.MaxValue);

    public static explicit operator uint(Float256 value) => (uint)value.Saturate(uint.MinValue, uint.MaxValue);

    public static explicit operator long(Float256 value) => (long)value.Saturate(long.MinValue, long.MaxValue);

    public static explicit operator ulong(Float256 value) => (ulong)value.Saturate(ulong.MinValue, ulong.MaxValue);

    public static explicit operator nint(Float256 value) => (nint)value.Saturate(nint.MinValue, nint.MaxValue);

    public static explicit operator nuint(Float256 value) => (nuint)value.Saturate(nuint.MinValue, nuint.MaxValue);

    public static explicit operator Int128(Float256 value) => (Int128)value.Saturate(Int128.MinValue, Int128.MaxValue);

    public static explicit operator UInt128(Float256 value) => (UInt128)value.Saturate(UInt128.MinValue, UInt128.MaxValue);

    public static explicit operator checked sbyte(Float256 value) => (sbyte)value.Checked(sbyte.MinValue, sbyte.MaxValue);

    public static explicit operator checked byte(Float256 value) => (byte)value.Checked(byte.MinValue, byte.MaxValue);

    public static explicit operator checked short(Float256 value) => (short)value.Checked(short.MinValue, short.MaxValue);

    public static explicit operator checked ushort(Float256 value) => (ushort)value.Checked(ushort.MinValue, ushort.MaxValue);

    public static explicit operator checked char(Float256 value) => (char)value.Checked(char.MinValue, char.MaxValue);

    public static explicit operator checked int(Float256 value) => (int)value.Checked(int.MinValue, int.MaxValue);

    public static explicit operator checked uint(Float256 value) => (uint)value.Checked(uint.MinValue, uint.MaxValue);

    public static explicit operator checked long(Float256 value) => (long)value.Checked(long.MinValue, long.MaxValue);

    public static explicit operator checked ulong(Float256 value) => (ulong)value.Checked(ulong.MinValue, ulong.MaxValue);

    public static explicit operator checked nint(Float256 value) => (nint)value.Checked(nint.MinValue, nint.MaxValue);

    public static explicit operator checked nuint(Float256 value) => (nuint)value.Checked(nuint.MinValue, nuint.MaxValue);

    public static explicit operator checked Int128(Float256 value) => (Int128)value.Checked(Int128.MinValue, Int128.MaxValue);

    public static explicit operator checked UInt128(Float256 value) => (UInt128)value.Checked(UInt128.MinValue, UInt128.MaxValue);

    /// <summary>Truncates toward zero and clamps to [min, max]; NaN gives 0 (.NET 9's saturating conversion).</summary>
    private BigInteger Saturate(BigInteger min, BigInteger max)
    {
        if (IsNaN(this))
        {
            return BigInteger.Zero;
        }

        if (IsInfinity(this))
        {
            return IsNegative(this) ? min : max;
        }

        return BigInteger.Clamp(F.Truncate(Big), min, max);
    }

    /// <summary>Truncates toward zero; throws <see cref="OverflowException"/> for NaN, infinities and results outside [min, max].</summary>
    private BigInteger Checked(BigInteger min, BigInteger max)
    {
        if (!IsFinite(this))
        {
            throw new OverflowException();
        }

        BigInteger n = F.Truncate(Big);
        return n < min || n > max ? throw new OverflowException() : n;
    }

    /// <summary>Converts <paramref name="value"/>, throwing <see cref="OverflowException"/> where it does not fit, as <c>double.CreateChecked</c>.</summary>
    public static Float256 CreateChecked<TOther>(TOther value)
        where TOther : INumberBase<TOther>
    {
        if (TryConvertFrom(value, out Float256 result) || TOther.TryConvertToChecked(value, out result))
        {
            return result;
        }

        throw new NotSupportedException($"Cannot convert {typeof(TOther)} to Float256.");
    }

    /// <summary>Converts <paramref name="value"/>, saturating where it does not fit, as <c>double.CreateSaturating</c>.</summary>
    public static Float256 CreateSaturating<TOther>(TOther value)
        where TOther : INumberBase<TOther>
    {
        if (TryConvertFrom(value, out Float256 result) || TOther.TryConvertToSaturating(value, out result))
        {
            return result;
        }

        throw new NotSupportedException($"Cannot convert {typeof(TOther)} to Float256.");
    }

    /// <summary>Converts <paramref name="value"/>, truncating where it does not fit, as <c>double.CreateTruncating</c>.</summary>
    public static Float256 CreateTruncating<TOther>(TOther value)
        where TOther : INumberBase<TOther>
    {
        if (TryConvertFrom(value, out Float256 result) || TOther.TryConvertToTruncating(value, out result))
        {
            return result;
        }

        throw new NotSupportedException($"Cannot convert {typeof(TOther)} to Float256.");
    }

    static bool INumberBase<Float256>.TryConvertFromChecked<TOther>(TOther value, out Float256 result) => TryConvertFrom(value, out result);

    static bool INumberBase<Float256>.TryConvertFromSaturating<TOther>(TOther value, out Float256 result) => TryConvertFrom(value, out result);

    static bool INumberBase<Float256>.TryConvertFromTruncating<TOther>(TOther value, out Float256 result) => TryConvertFrom(value, out result);

    private static bool TryConvertFrom<TOther>(TOther value, out Float256 result)
    {
        switch (value)
        {
            case Float256 v: result = v; return true;
            case Float128 v: result = (Float256)v; return true;
            case double v: result = v; return true;
            case float v: result = v; return true;
            case Half v: result = v; return true;
            case decimal v: result = (Float256)v; return true;
            case sbyte v: result = v; return true;
            case byte v: result = v; return true;
            case short v: result = v; return true;
            case ushort v: result = v; return true;
            case char v: result = v; return true;
            case int v: result = v; return true;
            case uint v: result = v; return true;
            case long v: result = v; return true;
            case ulong v: result = v; return true;
            case nint v: result = v; return true;
            case nuint v: result = v; return true;
            case Int128 v: result = v; return true;
            case UInt128 v: result = v; return true;
            case BigInteger v: result = (Float256)v; return true;
            default: result = default; return false;
        }
    }

    static bool INumberBase<Float256>.TryConvertToChecked<TOther>(Float256 value, [MaybeNullWhen(false)] out TOther result) =>
        TryConvertTo(value, saturate: false, out result);

    static bool INumberBase<Float256>.TryConvertToSaturating<TOther>(Float256 value, [MaybeNullWhen(false)] out TOther result) =>
        TryConvertTo(value, saturate: true, out result);

    static bool INumberBase<Float256>.TryConvertToTruncating<TOther>(Float256 value, [MaybeNullWhen(false)] out TOther result) =>
        TryConvertTo(value, saturate: true, out result);

    private static bool TryConvertTo<TOther>(Float256 value, bool saturate, [MaybeNullWhen(false)] out TOther result)
    {
        object? converted = Type.GetTypeCode(typeof(TOther)) switch
        {
            TypeCode.Double => (double)value,
            TypeCode.Single => (float)value,
            TypeCode.SByte => (sbyte)value.Integer(sbyte.MinValue, sbyte.MaxValue, saturate),
            TypeCode.Byte => (byte)value.Integer(byte.MinValue, byte.MaxValue, saturate),
            TypeCode.Int16 => (short)value.Integer(short.MinValue, short.MaxValue, saturate),
            TypeCode.UInt16 => (ushort)value.Integer(ushort.MinValue, ushort.MaxValue, saturate),
            TypeCode.Char => (char)value.Integer(char.MinValue, char.MaxValue, saturate),
            TypeCode.Int32 => (int)value.Integer(int.MinValue, int.MaxValue, saturate),
            TypeCode.UInt32 => (uint)value.Integer(uint.MinValue, uint.MaxValue, saturate),
            TypeCode.Int64 => (long)value.Integer(long.MinValue, long.MaxValue, saturate),
            TypeCode.UInt64 => (ulong)value.Integer(ulong.MinValue, ulong.MaxValue, saturate),
            TypeCode.Decimal => saturate ? SaturatingDecimal(value) : (decimal)value,
            _ => null,
        };

        if (converted is null)
        {
            if (typeof(TOther) == typeof(Half))
            {
                converted = (Half)value;
            }
            else if (typeof(TOther) == typeof(Float256))
            {
                converted = value;
            }
            else if (typeof(TOther) == typeof(Float128))
            {
                converted = (Float128)value;
            }
            else if (typeof(TOther) == typeof(nint))
            {
                converted = (nint)value.Integer(nint.MinValue, nint.MaxValue, saturate);
            }
            else if (typeof(TOther) == typeof(nuint))
            {
                converted = (nuint)value.Integer(nuint.MinValue, nuint.MaxValue, saturate);
            }
            else if (typeof(TOther) == typeof(Int128))
            {
                converted = (Int128)value.Integer(Int128.MinValue, Int128.MaxValue, saturate);
            }
            else if (typeof(TOther) == typeof(UInt128))
            {
                converted = (UInt128)value.Integer(UInt128.MinValue, UInt128.MaxValue, saturate);
            }
            else if (typeof(TOther) == typeof(BigInteger))
            {
                // BigInteger has no bounds to saturate to: NaN gives 0 when saturating, infinities always throw.
                converted = saturate && IsNaN(value) ? BigInteger.Zero : (BigInteger)value;
            }
        }

        if (converted is TOther typed)
        {
            result = typed;
            return true;
        }

        result = default;
        return false;
    }

    private BigInteger Integer(BigInteger min, BigInteger max, bool saturate) => saturate ? Saturate(min, max) : Checked(min, max);

    private static decimal SaturatingDecimal(Float256 value)
    {
        if (IsNaN(value))
        {
            return 0m;
        }

        if (value >= (Float256)decimal.MaxValue)
        {
            return decimal.MaxValue;
        }

        return value <= (Float256)decimal.MinValue ? decimal.MinValue : (decimal)value;
    }
}
