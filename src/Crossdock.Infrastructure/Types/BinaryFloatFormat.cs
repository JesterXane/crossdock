using System.Numerics;
using System.Runtime.CompilerServices;

[assembly: InternalsVisibleTo("Crossdock.Tests")]

namespace Crossdock.Infrastructure.Types;

/// <summary>The class of an IEEE 754 datum, after IEEE 754-2019 clause 3.4 (binary interchange format encodings).</summary>
internal enum FloatClass
{
    Zero,
    Finite,
    Infinity,
    NaN,
}

/// <summary>
/// An unpacked floating-point datum. For <see cref="FloatClass.Finite"/> and <see cref="FloatClass.Zero"/> the value is
/// <c>(−1)^Negative × Significand × 2^Exponent</c> exactly; <see cref="Significand"/> is never negative.
/// </summary>
internal readonly record struct FloatParts(bool Negative, FloatClass Class, BigInteger Significand, long Exponent)
{
    public bool IsNaN => Class == FloatClass.NaN;
    public bool IsInfinity => Class == FloatClass.Infinity;
    public bool IsZero => Class == FloatClass.Zero;
    public bool IsFinite => Class is FloatClass.Zero or FloatClass.Finite;
}

/// <summary>
/// One generic software implementation of an IEEE 754-2019 binary interchange format, parameterized by its exponent
/// width w and trailing significand width t (IEEE 754-2019, 3.4 and Table 3.5: binary32 w = 8, t = 23; binary64 w = 11,
/// t = 52; binary128 w = 15, t = 112; binary256 w = 19, t = 236). Data are passed as their encodings (bit patterns) held
/// in non-negative <see cref="BigInteger"/>s. Every arithmetic operation computes the exact result with integer arithmetic
/// and rounds it once, so it is correctly rounded in each of the five rounding-direction attributes (IEEE 754-2019, 4.3),
/// named here by <see cref="MidpointRounding"/>: <see cref="MidpointRounding.ToEven"/> is roundTiesToEven,
/// <see cref="MidpointRounding.AwayFromZero"/> roundTiesToAway, <see cref="MidpointRounding.ToZero"/> roundTowardZero,
/// <see cref="MidpointRounding.ToNegativeInfinity"/> roundTowardNegative and <see cref="MidpointRounding.ToPositiveInfinity"/>
/// roundTowardPositive (<see href="https://learn.microsoft.com/en-us/dotnet/api/system.midpointrounding"/>).
/// </summary>
/// <remarks>
/// NaN results follow IEEE 754-2019, 6.2: an operation with NaN operands returns the first NaN operand, quieted (its payload
/// kept); an invalid operation (7.2) with no NaN operand returns the default NaN, the positive quiet NaN whose trailing
/// significand has only the quiet bit set (6.2.1: the quiet bit is the first bit of the trailing significand).
/// Exceptions (clause 7) are not signalled as flags: invalid gives NaN, division by zero gives infinity, overflow and
/// underflow give their default results (7.4, 7.5).
/// </remarks>
internal sealed class BinaryFloatFormat
{
    public static readonly BinaryFloatFormat Binary16 = new(5, 10);
    public static readonly BinaryFloatFormat Binary32 = new(8, 23);
    public static readonly BinaryFloatFormat Binary64 = new(11, 52);
    public static readonly BinaryFloatFormat Binary128 = new(15, 112);
    public static readonly BinaryFloatFormat Binary256 = new(19, 236);

    private readonly BigInteger _signBit;
    private readonly BigInteger _hiddenBit;
    private readonly BigInteger _fractionMask;
    private readonly BigInteger _quietBit;
    private readonly BigInteger _significandLimit;
    private readonly int _maxBiasedExponent;

    public BinaryFloatFormat(int exponentBits, int fractionBits)
    {
        if (exponentBits is < 2 or > 30)
        {
            throw new ArgumentOutOfRangeException(nameof(exponentBits));
        }

        if (fractionBits < 1)
        {
            throw new ArgumentOutOfRangeException(nameof(fractionBits));
        }

        ExponentBits = exponentBits;
        FractionBits = fractionBits;
        TotalBits = 1 + exponentBits + fractionBits;
        Bias = (1 << (exponentBits - 1)) - 1;
        _maxBiasedExponent = (1 << exponentBits) - 1;
        _signBit = BigInteger.One << (TotalBits - 1);
        _hiddenBit = BigInteger.One << fractionBits;
        _significandLimit = _hiddenBit << 1;
        _fractionMask = _hiddenBit - 1;
        _quietBit = BigInteger.One << (fractionBits - 1);
        PositiveInfinity = (BigInteger)_maxBiasedExponent << fractionBits;
        NegativeInfinity = PositiveInfinity | _signBit;
        DefaultNaN = PositiveInfinity | _quietBit;
        MaxFinite = ((BigInteger)(_maxBiasedExponent - 1) << fractionBits) | _fractionMask;
        One = (BigInteger)Bias << fractionBits;
        AllBits = (BigInteger.One << TotalBits) - 1;
    }

    /// <summary>w, the exponent field width.</summary>
    public int ExponentBits { get; }

    /// <summary>t, the trailing significand field width.</summary>
    public int FractionBits { get; }

    /// <summary>k = 1 + w + t, the storage width.</summary>
    public int TotalBits { get; }

    /// <summary>p = t + 1, the precision in bits.</summary>
    public int Precision => FractionBits + 1;

    /// <summary>The exponent bias, emax (IEEE 754-2019, 3.4).</summary>
    public int Bias { get; }

    /// <summary>emax = bias.</summary>
    public int MaxExponent => Bias;

    /// <summary>emin = 1 − emax.</summary>
    public int MinExponent => 1 - Bias;

    /// <summary>The exponent of the least significant significand bit of a subnormal: emin − t.</summary>
    public long MinQuantumExponent => MinExponent - FractionBits;

    public BigInteger PositiveInfinity { get; }

    public BigInteger NegativeInfinity { get; }

    public BigInteger DefaultNaN { get; }

    public BigInteger MaxFinite { get; }

    public BigInteger One { get; }

    public BigInteger AllBits { get; }

    public BigInteger SignBit => _signBit;

    public BigInteger QuietBit => _quietBit;

    public BigInteger FractionMask => _fractionMask;

    public int MaxBiasedExponent => _maxBiasedExponent;

    // ---- Encoding --------------------------------------------------------------------------------------------------

    public bool IsNegative(BigInteger bits) => !(bits & _signBit).IsZero;

    public int BiasedExponent(BigInteger bits) => (int)((bits >> FractionBits) & _maxBiasedExponent);

    public BigInteger Fraction(BigInteger bits) => bits & _fractionMask;

    public bool IsNaN(BigInteger bits) => BiasedExponent(bits) == _maxBiasedExponent && !Fraction(bits).IsZero;

    public bool IsSignalingNaN(BigInteger bits) => IsNaN(bits) && (bits & _quietBit).IsZero;

    public bool IsInfinity(BigInteger bits) => BiasedExponent(bits) == _maxBiasedExponent && Fraction(bits).IsZero;

    public bool IsZero(BigInteger bits) => (bits & ~_signBit & AllBits).IsZero;

    public bool IsFinite(BigInteger bits) => BiasedExponent(bits) != _maxBiasedExponent;

    public bool IsSubnormal(BigInteger bits) => BiasedExponent(bits) == 0 && !Fraction(bits).IsZero;

    public bool IsNormal(BigInteger bits)
    {
        int e = BiasedExponent(bits);
        return e != 0 && e != _maxBiasedExponent;
    }

    public BigInteger Negate(BigInteger bits) => bits ^ _signBit;

    public BigInteger Abs(BigInteger bits) => bits & ~_signBit & AllBits;

    public BigInteger Quiet(BigInteger bits) => bits | _quietBit;

    public BigInteger Zero(bool negative) => negative ? _signBit : BigInteger.Zero;

    public BigInteger Infinity(bool negative) => negative ? NegativeInfinity : PositiveInfinity;

    public BigInteger Pack(bool negative, int biasedExponent, BigInteger fraction) =>
        (negative ? _signBit : BigInteger.Zero) | ((BigInteger)biasedExponent << FractionBits) | fraction;

    public FloatParts Unpack(BigInteger bits)
    {
        bool negative = IsNegative(bits);
        int e = BiasedExponent(bits);
        BigInteger f = Fraction(bits);
        if (e == _maxBiasedExponent)
        {
            return new FloatParts(negative, f.IsZero ? FloatClass.Infinity : FloatClass.NaN, f, 0);
        }

        if (e == 0)
        {
            return new FloatParts(negative, f.IsZero ? FloatClass.Zero : FloatClass.Finite, f, MinQuantumExponent);
        }

        return new FloatParts(negative, FloatClass.Finite, f | _hiddenBit, (long)e - Bias - FractionBits);
    }

    // ---- Rounding ---------------------------------------------------------------------------------------------------

    public static void CheckMode(MidpointRounding mode)
    {
        if (mode is < MidpointRounding.ToEven or > MidpointRounding.ToPositiveInfinity)
        {
            throw new ArgumentOutOfRangeException(nameof(mode), mode, "Not a MidpointRounding member.");
        }
    }

    /// <summary>
    /// Whether to add one unit to a truncated magnitude: <paramref name="guard"/> is the first discarded bit,
    /// <paramref name="rest"/> whether any later discarded bit (or the sticky remainder) is non-zero.
    /// </summary>
    public static bool RoundsUp(bool negative, bool lastKeptBitOdd, bool guard, bool rest, MidpointRounding mode) => mode switch
    {
        MidpointRounding.ToEven => guard && (rest || lastKeptBitOdd),
        MidpointRounding.AwayFromZero => guard,
        MidpointRounding.ToZero => false,
        MidpointRounding.ToNegativeInfinity => negative && (guard || rest),
        MidpointRounding.ToPositiveInfinity => !negative && (guard || rest),
        _ => throw new ArgumentOutOfRangeException(nameof(mode)),
    };

    /// <summary>
    /// Returns the integer <c>(magnitude + δ) / 2^shift</c> rounded in
    /// <paramref name="mode"/>, where <paramref name="sticky"/> says the true magnitude is a little more than
    /// <paramref name="magnitude"/> (by less than one unit of its last place).
    /// </summary>
    public static BigInteger ShiftRightRounded(BigInteger magnitude, long shift, bool negative, bool sticky, MidpointRounding mode)
    {
        BigInteger kept;
        bool guard;
        bool rest;
        if (shift <= 0)
        {
            kept = magnitude << checked((int)-shift);
            guard = false;
            rest = sticky;
        }
        else if (shift > magnitude.GetBitLength() + 1)
        {
            kept = BigInteger.Zero;
            guard = false;
            rest = !magnitude.IsZero || sticky;
        }
        else
        {
            int s = (int)shift;
            kept = magnitude >> s;
            BigInteger remainder = magnitude - (kept << s);
            BigInteger half = BigInteger.One << (s - 1);
            guard = remainder >= half;
            rest = (guard ? remainder != half : !remainder.IsZero) || sticky;
        }

        return RoundsUp(negative, !kept.IsEven, guard, rest, mode) ? kept + 1 : kept;
    }

    /// <summary>
    /// The datum nearest, in <paramref name="mode"/>, to <c>(−1)^negative × (magnitude + δ) × 2^exponent</c>, where δ is 0
    /// when <paramref name="sticky"/> is false and strictly between 0 and 1 when it is true. Handles subnormal results,
    /// overflow (IEEE 754-2019, 7.4) and underflow to zero, which keeps the sign.
    /// </summary>
    public BigInteger Round(bool negative, BigInteger magnitude, long exponent, bool sticky, MidpointRounding mode)
    {
        if (magnitude.IsZero && !sticky)
        {
            return Zero(negative);
        }

        long top = exponent + magnitude.GetBitLength() - 1;
        long quantum = Math.Max(top - FractionBits, MinQuantumExponent);
        BigInteger kept = ShiftRightRounded(magnitude, quantum - exponent, negative, sticky, mode);
        if (kept == _significandLimit)
        {
            kept >>= 1;
            quantum++;
        }

        if (kept >= _hiddenBit)
        {
            long biased = quantum + FractionBits + Bias;
            if (biased >= _maxBiasedExponent)
            {
                return Overflow(negative, mode);
            }

            return Pack(negative, (int)biased, kept - _hiddenBit);
        }

        return Pack(negative, 0, kept);
    }

    /// <summary>The default result of overflow (IEEE 754-2019, 7.4): infinity or the largest finite magnitude, by mode.</summary>
    public BigInteger Overflow(bool negative, MidpointRounding mode)
    {
        bool toInfinity = mode switch
        {
            MidpointRounding.ToEven or MidpointRounding.AwayFromZero => true,
            MidpointRounding.ToZero => false,
            MidpointRounding.ToNegativeInfinity => negative,
            MidpointRounding.ToPositiveInfinity => !negative,
            _ => throw new ArgumentOutOfRangeException(nameof(mode)),
        };
        return toInfinity ? Infinity(negative) : (negative ? MaxFinite | _signBit : MaxFinite);
    }

    /// <summary>
    /// The datum nearest to the exact value <c>(−1)^negative × numerator / denominator × 2^exponent</c>
    /// (<paramref name="numerator"/> and <paramref name="denominator"/> positive), correctly rounded.
    /// </summary>
    public BigInteger RoundRational(bool negative, BigInteger numerator, BigInteger denominator, long exponent, MidpointRounding mode)
    {
        if (numerator.IsZero)
        {
            return Zero(negative);
        }

        long k = Math.Max(0, Precision + 3 + denominator.GetBitLength() - numerator.GetBitLength());
        BigInteger quotient = BigInteger.DivRem(numerator << (int)k, denominator, out BigInteger remainder);
        return Round(negative, quotient, exponent - k, !remainder.IsZero, mode);
    }

    // ---- NaN propagation ------------------------------------------------------------------------------------------

    private BigInteger FirstNaN(BigInteger a, BigInteger b) => IsNaN(a) ? Quiet(a) : Quiet(b);

    private BigInteger FirstNaN(BigInteger a, BigInteger b, BigInteger c) =>
        IsNaN(a) ? Quiet(a) : IsNaN(b) ? Quiet(b) : Quiet(c);

    // ---- Arithmetic (IEEE 754-2019, 5.4.1) -------------------------------------------------------------------------

    public BigInteger Add(BigInteger a, BigInteger b, MidpointRounding mode)
    {
        CheckMode(mode);
        FloatParts x = Unpack(a);
        FloatParts y = Unpack(b);
        if (x.IsNaN || y.IsNaN)
        {
            return FirstNaN(a, b);
        }

        if (x.IsInfinity)
        {
            return y.IsInfinity && x.Negative != y.Negative ? DefaultNaN : a;
        }

        if (y.IsInfinity)
        {
            return b;
        }

        return AddExact(x, y, mode);
    }

    public BigInteger Subtract(BigInteger a, BigInteger b, MidpointRounding mode) =>
        IsNaN(a) || IsNaN(b) ? FirstNaN(a, b) : Add(a, Negate(b), mode);

    /// <summary>Rounds the exact sum of two finite values (either may be zero, and neither need be representable).</summary>
    private BigInteger AddExact(FloatParts x, FloatParts y, MidpointRounding mode)
    {
        if (x.Significand.IsZero && y.Significand.IsZero)
        {
            // IEEE 754-2019, 6.3: x + x = x when both zeros have one sign; otherwise +0, or −0 in roundTowardNegative.
            return Zero(x.Negative == y.Negative ? x.Negative : mode == MidpointRounding.ToNegativeInfinity);
        }

        if (x.Significand.IsZero)
        {
            return Round(y.Negative, y.Significand, y.Exponent, false, mode);
        }

        if (y.Significand.IsZero)
        {
            return Round(x.Negative, x.Significand, x.Exponent, false, mode);
        }

        long e = Math.Min(x.Exponent, y.Exponent);
        BigInteger xs = x.Significand << checked((int)(x.Exponent - e));
        BigInteger ys = y.Significand << checked((int)(y.Exponent - e));
        BigInteger sum = (x.Negative ? -xs : xs) + (y.Negative ? -ys : ys);
        if (sum.IsZero)
        {
            return Zero(mode == MidpointRounding.ToNegativeInfinity);
        }

        return Round(sum.Sign < 0, BigInteger.Abs(sum), e, false, mode);
    }

    public BigInteger Multiply(BigInteger a, BigInteger b, MidpointRounding mode)
    {
        CheckMode(mode);
        FloatParts x = Unpack(a);
        FloatParts y = Unpack(b);
        if (x.IsNaN || y.IsNaN)
        {
            return FirstNaN(a, b);
        }

        bool negative = x.Negative != y.Negative;
        if (x.IsInfinity || y.IsInfinity)
        {
            return x.IsZero || y.IsZero ? DefaultNaN : Infinity(negative);
        }

        if (x.IsZero || y.IsZero)
        {
            return Zero(negative);
        }

        return Round(negative, x.Significand * y.Significand, x.Exponent + y.Exponent, false, mode);
    }

    public BigInteger Divide(BigInteger a, BigInteger b, MidpointRounding mode)
    {
        CheckMode(mode);
        FloatParts x = Unpack(a);
        FloatParts y = Unpack(b);
        if (x.IsNaN || y.IsNaN)
        {
            return FirstNaN(a, b);
        }

        bool negative = x.Negative != y.Negative;
        if (x.IsInfinity)
        {
            return y.IsInfinity ? DefaultNaN : Infinity(negative);
        }

        if (y.IsInfinity)
        {
            return Zero(negative);
        }

        if (y.IsZero)
        {
            return x.IsZero ? DefaultNaN : Infinity(negative);
        }

        if (x.IsZero)
        {
            return Zero(negative);
        }

        return RoundRational(negative, x.Significand, y.Significand, x.Exponent - y.Exponent, mode);
    }

    public BigInteger SquareRoot(BigInteger a, MidpointRounding mode)
    {
        CheckMode(mode);
        FloatParts x = Unpack(a);
        if (x.IsNaN)
        {
            return Quiet(a);
        }

        if (x.IsZero)
        {
            return a; // IEEE 754-2019, 6.3: sqrt(−0) is −0.
        }

        if (x.Negative)
        {
            return DefaultNaN;
        }

        if (x.IsInfinity)
        {
            return a;
        }

        BigInteger m = x.Significand;
        long e = x.Exponent;
        if ((e & 1) != 0)
        {
            m <<= 1;
            e--;
        }

        long k = Math.Max(0, Precision + 3 - (m.GetBitLength() / 2));
        BigInteger n = m << (int)(2 * k);
        BigInteger root = IntegerSqrt(n);
        return Round(false, root, (e / 2) - k, root * root != n, mode);
    }

    /// <summary>fusedMultiplyAdd (IEEE 754-2019, 5.4.1): (a × b) + c computed exactly and rounded once.</summary>
    public BigInteger FusedMultiplyAdd(BigInteger a, BigInteger b, BigInteger c, MidpointRounding mode)
    {
        CheckMode(mode);
        FloatParts x = Unpack(a);
        FloatParts y = Unpack(b);
        FloatParts z = Unpack(c);
        if (x.IsNaN || y.IsNaN || z.IsNaN)
        {
            return FirstNaN(a, b, c);
        }

        bool productNegative = x.Negative != y.Negative;
        if (x.IsInfinity || y.IsInfinity)
        {
            if (x.IsZero || y.IsZero)
            {
                return DefaultNaN;
            }

            return z.IsInfinity && z.Negative != productNegative ? DefaultNaN : Infinity(productNegative);
        }

        if (z.IsInfinity)
        {
            return c;
        }

        FloatParts product = x.IsZero || y.IsZero
            ? new FloatParts(productNegative, FloatClass.Zero, BigInteger.Zero, 0)
            : new FloatParts(productNegative, FloatClass.Finite, x.Significand * y.Significand, x.Exponent + y.Exponent);
        return AddExact(product, z, mode);
    }

    /// <summary>remainder (IEEE 754-2019, 5.3.1): x − y × n, n the integer nearest x / y, ties to even. Always exact.</summary>
    public BigInteger Remainder(BigInteger a, BigInteger b) => RemainderCore(a, b, nearest: true);

    /// <summary>The truncated remainder x − y × trunc(x / y), with the sign of x, as C's fmod and .NET's <c>%</c> on double. Always exact.</summary>
    public BigInteger TruncatedRemainder(BigInteger a, BigInteger b) => RemainderCore(a, b, nearest: false);

    private BigInteger RemainderCore(BigInteger a, BigInteger b, bool nearest)
    {
        FloatParts x = Unpack(a);
        FloatParts y = Unpack(b);
        if (x.IsNaN || y.IsNaN)
        {
            return FirstNaN(a, b);
        }

        if (x.IsInfinity || y.IsZero)
        {
            return DefaultNaN;
        }

        if (y.IsInfinity || x.IsZero)
        {
            return a;
        }

        long e = Math.Min(x.Exponent, y.Exponent);
        BigInteger xs = x.Significand << checked((int)(x.Exponent - e));
        BigInteger ys = y.Significand << checked((int)(y.Exponent - e));
        BigInteger n = BigInteger.DivRem(xs, ys, out BigInteger r);
        if (nearest)
        {
            int c = (r << 1).CompareTo(ys);
            if (c > 0 || (c == 0 && !n.IsEven))
            {
                r -= ys;
            }
        }

        if (r.IsZero)
        {
            return Zero(x.Negative);
        }

        return Round(x.Negative != (r.Sign < 0), BigInteger.Abs(r), e, false, MidpointRounding.ToEven);
    }

    /// <summary>roundToIntegral (IEEE 754-2019, 5.3.1) in the given direction; keeps the sign of a zero result.</summary>
    public BigInteger RoundToIntegral(BigInteger a, MidpointRounding mode)
    {
        CheckMode(mode);
        FloatParts x = Unpack(a);
        if (x.IsNaN)
        {
            return Quiet(a);
        }

        if (!x.IsFinite || x.IsZero || x.Exponent >= 0)
        {
            return a;
        }

        BigInteger n = ShiftRightRounded(x.Significand, -x.Exponent, x.Negative, false, mode);
        return Round(x.Negative, n, 0, false, mode);
    }

    /// <summary>scaleB (IEEE 754-2019, 5.3.3): x × 2^n, rounded.</summary>
    public BigInteger ScaleB(BigInteger a, long n, MidpointRounding mode)
    {
        CheckMode(mode);
        FloatParts x = Unpack(a);
        if (x.IsNaN)
        {
            return Quiet(a);
        }

        if (!x.IsFinite || x.IsZero)
        {
            return a;
        }

        // Clamp n so the exponent arithmetic cannot overflow; any n past the clamp already overflows or underflows.
        long limit = 4L * (Bias + Precision) + 8;
        n = Math.Clamp(n, -limit, limit);
        return Round(x.Negative, x.Significand, x.Exponent + n, false, mode);
    }

    /// <summary>logB (IEEE 754-2019, 5.3.3) for finite non-zero x: the exponent of its leading bit.</summary>
    public long LogB(BigInteger a)
    {
        FloatParts x = Unpack(a);
        return x.Exponent + x.Significand.GetBitLength() - 1;
    }

    /// <summary>nextUp (IEEE 754-2019, 5.3.1).</summary>
    public BigInteger NextUp(BigInteger a)
    {
        if (IsNaN(a))
        {
            return Quiet(a);
        }

        if (a == PositiveInfinity)
        {
            return a;
        }

        if (IsZero(a))
        {
            return BigInteger.One;
        }

        return IsNegative(a) ? (a == (_signBit | BigInteger.One) ? _signBit : a - 1) : a + 1;
    }

    /// <summary>nextDown (IEEE 754-2019, 5.3.1): −nextUp(−x).</summary>
    public BigInteger NextDown(BigInteger a) => IsNaN(a) ? Quiet(a) : Negate(NextUp(Negate(a)));

    // ---- Conversions (IEEE 754-2019, 5.4.2) -------------------------------------------------------------------------

    /// <summary>
    /// Converts a datum of <paramref name="source"/> to this format. A NaN keeps its sign and the leading bits of its
    /// payload (shifted to the top of the trailing significand) and is quieted.
    /// </summary>
    public BigInteger ConvertFrom(BinaryFloatFormat source, BigInteger bits, MidpointRounding mode)
    {
        CheckMode(mode);
        FloatParts x = source.Unpack(bits);
        switch (x.Class)
        {
            case FloatClass.NaN:
                int shift = FractionBits - source.FractionBits;
                BigInteger fraction = shift >= 0 ? x.Significand << shift : x.Significand >> -shift;
                return Pack(x.Negative, _maxBiasedExponent, fraction | _quietBit);
            case FloatClass.Infinity:
                return Infinity(x.Negative);
            case FloatClass.Zero:
                return Zero(x.Negative);
            default:
                return Round(x.Negative, x.Significand, x.Exponent, false, mode);
        }
    }

    public BigInteger FromInteger(BigInteger value, MidpointRounding mode) =>
        value.IsZero ? BigInteger.Zero : Round(value.Sign < 0, BigInteger.Abs(value), 0, false, mode);

    /// <summary>The integer part (toward zero) of a finite datum.</summary>
    public BigInteger Truncate(BigInteger bits)
    {
        FloatParts x = Unpack(bits);
        if (!x.IsFinite)
        {
            throw new OverflowException();
        }

        BigInteger magnitude = x.Exponent >= 0
            ? x.Significand << checked((int)x.Exponent)
            : x.Exponent < -x.Significand.GetBitLength() ? BigInteger.Zero : x.Significand >> (int)-x.Exponent;
        return x.Negative ? -magnitude : magnitude;
    }

    public bool IsInteger(BigInteger bits)
    {
        FloatParts x = Unpack(bits);
        if (x.IsZero)
        {
            return true;
        }

        if (x.Class != FloatClass.Finite)
        {
            return false;
        }

        return x.Exponent >= 0 || TrailingZeros(x.Significand) >= -x.Exponent;
    }

    public static long TrailingZeros(BigInteger value)
    {
        if (value.IsZero)
        {
            return 0;
        }

        return (long)BigInteger.TrailingZeroCount(value);
    }

    // ---- Comparison (IEEE 754-2019, 5.11) ---------------------------------------------------------------------------

    /// <summary>Compares two data numerically: −1, 0 or 1, or null when they are unordered (a NaN is involved). −0 = +0.</summary>
    public int? Compare(BigInteger a, BigInteger b)
    {
        if (IsNaN(a) || IsNaN(b))
        {
            return null;
        }

        bool az = IsZero(a);
        bool bz = IsZero(b);
        if (az && bz)
        {
            return 0;
        }

        bool an = IsNegative(a) && !az;
        bool bn = IsNegative(b) && !bz;
        if (an != bn)
        {
            return an ? -1 : 1;
        }

        int c = Abs(a).CompareTo(Abs(b));
        return an ? -c : c;
    }

    // ---- Helpers ----------------------------------------------------------------------------------------------------

    /// <summary>⌊√n⌋ for n ≥ 0, by Newton's iteration on integers.</summary>
    public static BigInteger IntegerSqrt(BigInteger n)
    {
        if (n.Sign < 0)
        {
            throw new ArgumentOutOfRangeException(nameof(n));
        }

        if (n < 2)
        {
            return n;
        }

        BigInteger x = BigInteger.One << (int)((n.GetBitLength() + 1) / 2);
        while (true)
        {
            BigInteger y = (x + (n / x)) >> 1;
            if (y >= x)
            {
                return x;
            }

            x = y;
        }
    }
}
