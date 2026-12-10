using System.Numerics;

namespace Crossdock.Infrastructure.Types;

/// <summary>
/// The elementary functions of IEEE 754-2019 clause 9.2 ("Additional mathematical operations") and the other functions
/// .NET's <c>IFloatingPointIeee754&lt;T&gt;</c> requires, for any <see cref="BinaryFloatFormat"/>, on encodings held in
/// <see cref="BigInteger"/>s. Results are rounded to nearest, ties to even.
/// </summary>
/// <remarks>
/// <para>
/// Method. Special operands (NaN, infinities, zeros) and every input whose exact result is representable or is a
/// rounding midpoint are settled first, exactly. The other results are irrational (by the Lindemann–Weierstrass theorem
/// for exp, log, the trigonometric and hyperbolic functions and their inverses at non-trivial rational arguments, and by
/// Niven's theorem for the π-scaled functions), so they are never on a rounding boundary. Those are evaluated with Ziv's
/// strategy (A. Ziv, "Fast evaluation of elementary mathematical functions with correctly rounded last bit", ACM TOMS
/// 17(3), 1991): an approximation with relative error below 2^−w is computed by the kernels, both ends of its error
/// interval are rounded, and if they differ w is doubled. w starts at p + 32 and stops at 32 × (p + 32); at the cap the
/// approximation itself is rounded. The result is correctly rounded whenever the kernels' error bound holds (a hand
/// analysis with guard bits, see the kernels) and the loop ends before the cap; at the cap it is faithful (within one
/// unit in the last place).
/// </para>
/// <para>
/// <see cref="Cbrt"/>, <see cref="RootN"/>, <see cref="Hypot"/> and <see cref="ReciprocalSqrt"/> are computed exactly with
/// integer roots and a sticky bit, so they are always correctly rounded.
/// </para>
/// <para>
/// Special values follow IEEE 754-2019, 9.2.1, which .NET's <c>Math</c> functions also follow
/// (<see href="https://learn.microsoft.com/en-us/dotnet/api/system.math"/>). Where .NET's <c>double</c> helpers differ
/// from 9.2.1 (for example <c>double.ExpM1(-0.0)</c> is +0 because it is computed as <c>Exp(x) − 1</c>), this class
/// follows 9.2.1. A NaN operand gives the first NaN operand, quieted; an invalid operation gives the default NaN.
/// </para>
/// </remarks>
internal static partial class BinaryFloatMath
{
    private const MidpointRounding Nearest = MidpointRounding.ToEven;

    // ---- Ziv's strategy ---------------------------------------------------------------------------------------------

    private static BigInteger RoundValue(BinaryFloatFormat f, BigInteger m, long e) =>
        m.Sign < 0 ? f.Round(true, -m, e, false, Nearest) : f.Round(false, m, e, false, Nearest);

    /// <summary>Rounds the value the kernel approximates (kernel(w) has relative error below 2^−w).</summary>
    private static BigInteger Ziv(BinaryFloatFormat f, Func<int, BigFloat> kernel)
    {
        int w = f.Precision + 32;
        int cap = 32 * (f.Precision + 32);
        while (true)
        {
            BigFloat a = kernel(w);
            long length = BigInteger.Abs(a.M).GetBitLength();
            if (length < w + 16)
            {
                int shift = (int)(w + 16 - length);
                a = new BigFloat(a.M << shift, a.E - shift);
            }

            BigInteger error = (BigInteger.Abs(a.M) >> w) + 1;
            BigInteger low = RoundValue(f, a.M - error, a.E);
            BigInteger high = RoundValue(f, a.M + error, a.E);
            if (low == high)
            {
                return low;
            }

            if (w >= cap)
            {
                return RoundValue(f, a.M, a.E);
            }

            w *= 2;
        }
    }

    private static BigInteger ZivSigned(BinaryFloatFormat f, bool negative, Func<int, BigFloat> kernel)
    {
        BigInteger result = Ziv(f, kernel);
        return negative ? f.Negate(result) : result;
    }

    // ---- Helpers ----------------------------------------------------------------------------------------------------

    private static long LogB(FloatParts x) => x.Exponent + x.Significand.GetBitLength() - 1;

    /// <summary>Whether |x| is so small that f(x) rounds to x when f(x) = x(1 + O(x²)) (threshold 2^−((p+3)/2) − 1).</summary>
    private static bool IsTinyForOddFunction(BinaryFloatFormat f, FloatParts x) => LogB(x) < -((f.Precision + 3) / 2) - 1;

    private static BigInteger FirstNaN(BinaryFloatFormat f, BigInteger a, BigInteger b) => f.IsNaN(a) ? f.Quiet(a) : f.Quiet(b);

    private static BigInteger Exact(BinaryFloatFormat f, bool negative, BigInteger m, long e) => f.Round(negative, m, e, false, Nearest);

    private static BigInteger Half(BinaryFloatFormat f, bool negative) => Exact(f, negative, 1, -1);

    private static BigInteger Quarter(BinaryFloatFormat f, bool negative) => Exact(f, negative, 1, -2);

    private static bool IsOddInteger(FloatParts y)
    {
        if (y.Class != FloatClass.Finite || y.Exponent > 0)
        {
            return false;
        }

        long shift = -y.Exponent;
        if (shift >= y.Significand.GetBitLength())
        {
            return false;
        }

        BigInteger mask = (BigInteger.One << (int)shift) - 1;
        return (y.Significand & mask).IsZero && !((y.Significand >> (int)shift) & 1).IsZero;
    }

    private static bool IsInteger(FloatParts y) =>
        y.Class == FloatClass.Zero || (y.Class == FloatClass.Finite && (y.Exponent >= 0 || BinaryFloatFormat.TrailingZeros(y.Significand) >= -y.Exponent));

    /// <summary>Splits a positive finite x into an odd integer and a power of two: x = odd × 2^k.</summary>
    private static (BigInteger Odd, long K) OddAndPower(FloatParts x)
    {
        long tz = BinaryFloatFormat.TrailingZeros(x.Significand);
        return (x.Significand >> (int)tz, x.Exponent + tz);
    }

    private static long FloorDiv(long a, long b)
    {
        long q = a / b;
        return (a % b != 0 && ((a < 0) != (b < 0))) ? q - 1 : q;
    }

    /// <summary>⌊n^(1/k)⌋ for n ≥ 0, k ≥ 1, by Newton's iteration on integers.</summary>
    internal static BigInteger IntegerRoot(BigInteger n, long k)
    {
        if (k == 1 || n < 2)
        {
            return n;
        }

        if (k == 2)
        {
            return BinaryFloatFormat.IntegerSqrt(n);
        }

        long bits = n.GetBitLength();
        if (k >= bits)
        {
            return BigInteger.One;
        }

        // Start just above the root (a double estimate raised by 2^−30 relative, plus one), so Newton's iteration, which
        // decreases monotonically from any start at or above the root, converges quadratically.
        BigInteger top = n >> (int)Math.Max(0, bits - 60);
        double log2 = Math.Log2((double)top) + Math.Max(0, bits - 60);
        double rootLog = (log2 / k) + 1e-9;
        BigInteger x;
        if (rootLog < 50)
        {
            x = new BigInteger(Math.Ceiling(Math.Pow(2, rootLog))) + 1;
        }
        else
        {
            long shift = (long)Math.Floor(rootLog) - 50;
            x = (new BigInteger(Math.Ceiling(Math.Pow(2, rootLog - shift))) + 1) << (int)shift;
        }

        if (BigInteger.Pow(x, (int)k) < n)
        {
            x = BigInteger.One << (int)((bits + k - 1) / k);
        }

        while (true)
        {
            BigInteger y = (((k - 1) * x) + (n / BigInteger.Pow(x, (int)(k - 1)))) / k;
            if (y >= x)
            {
                return x;
            }

            x = y;
        }
    }

    /// <summary>
    /// The result of 2^t when t·(the format's range) is clearly outside the format: +∞ or +0; null when t may be in range.
    /// <paramref name="log2Factor"/> converts x to t = x × log2Factor (a positive constant ≥ 1).
    /// </summary>
    private static BigInteger? ExpOutOfRange(BinaryFloatFormat f, FloatParts x, double log2Factor)
    {
        long limit = f.MaxExponent + f.Precision + 8;
        if (LogB(x) >= new BigInteger(limit).GetBitLength())
        {
            return x.Negative ? f.Zero(false) : f.PositiveInfinity;
        }

        double t = BigFloat.From(x).ToDouble() * log2Factor;
        if (t > f.MaxExponent + 1.5)
        {
            return f.PositiveInfinity;
        }

        if (t < f.MinQuantumExponent - 2.5)
        {
            return f.Zero(false);
        }

        return null;
    }

    // ---- Constants ----------------------------------------------------------------------------------------------------

    /// <summary>π, correctly rounded.</summary>
    public static BigInteger Pi(BinaryFloatFormat f) => Ziv(f, w => PiValue(w + 64));

    /// <summary>τ = 2π, correctly rounded.</summary>
    public static BigInteger Tau(BinaryFloatFormat f) => Ziv(f, w => PiValue(w + 64).ScaleB(1));

    /// <summary>e, correctly rounded.</summary>
    public static BigInteger E(BinaryFloatFormat f) => Ziv(f, w => ExpCore(BigFloat.One, w + 64));

    // ---- Exponentials -----------------------------------------------------------------------------------------------

    /// <summary>exp (IEEE 754-2019, 9.2).</summary>
    public static BigInteger Exp(BinaryFloatFormat f, BigInteger a)
    {
        FloatParts x = f.Unpack(a);
        switch (x.Class)
        {
            case FloatClass.NaN:
                return f.Quiet(a);
            case FloatClass.Infinity:
                return x.Negative ? f.Zero(false) : a;
            case FloatClass.Zero:
                return f.One;
        }

        if (LogB(x) < -(f.Precision + 2))
        {
            return f.One;
        }

        return ExpOutOfRange(f, x, 1.4426950408889634) ?? Ziv(f, w => ExpCore(BigFloat.From(x), w + 64));
    }

    /// <summary>exp2 (IEEE 754-2019, 9.2): exact for integer x.</summary>
    public static BigInteger Exp2(BinaryFloatFormat f, BigInteger a)
    {
        FloatParts x = f.Unpack(a);
        switch (x.Class)
        {
            case FloatClass.NaN:
                return f.Quiet(a);
            case FloatClass.Infinity:
                return x.Negative ? f.Zero(false) : a;
            case FloatClass.Zero:
                return f.One;
        }

        if (LogB(x) < -(f.Precision + 2))
        {
            return f.One;
        }

        BigInteger? outside = ExpOutOfRange(f, x, 1.0);
        if (outside is not null)
        {
            return outside.Value;
        }

        if (IsInteger(x))
        {
            return Exact(f, false, 1, (long)f.Truncate(a));
        }

        return Ziv(f, w => ExpCore(BigFloat.Mul(BigFloat.From(x), Ln2Value(w + 96), w + 96), w + 64));
    }

    /// <summary>exp10 (IEEE 754-2019, 9.2): correctly rounded from the exact rational 10^n for integer n.</summary>
    public static BigInteger Exp10(BinaryFloatFormat f, BigInteger a)
    {
        FloatParts x = f.Unpack(a);
        switch (x.Class)
        {
            case FloatClass.NaN:
                return f.Quiet(a);
            case FloatClass.Infinity:
                return x.Negative ? f.Zero(false) : a;
            case FloatClass.Zero:
                return f.One;
        }

        if (LogB(x) < -(f.Precision + 4))
        {
            return f.One;
        }

        BigInteger? outside = ExpOutOfRange(f, x, 3.3219280948873622);
        if (outside is not null)
        {
            return outside.Value;
        }

        if (IsInteger(x))
        {
            int n = (int)f.Truncate(a);
            return n >= 0
                ? Exact(f, false, BigInteger.Pow(10, n), 0)
                : f.RoundRational(false, BigInteger.One, BigInteger.Pow(10, -n), 0, Nearest);
        }

        return Ziv(f, w => ExpCore(BigFloat.Mul(BigFloat.From(x), Ln10Value(w + 96), w + 96), w + 64));
    }

    /// <summary>expm1 (IEEE 754-2019, 9.2): e^x − 1.</summary>
    public static BigInteger ExpM1(BinaryFloatFormat f, BigInteger a) => ExpM1Scaled(f, a, 0, 1.4426950408889634);

    /// <summary>exp2m1 (IEEE 754-2019, 9.2): 2^x − 1.</summary>
    public static BigInteger Exp2M1(BinaryFloatFormat f, BigInteger a) => ExpM1Scaled(f, a, 2, 1.0);

    /// <summary>exp10m1 (IEEE 754-2019, 9.2): 10^x − 1.</summary>
    public static BigInteger Exp10M1(BinaryFloatFormat f, BigInteger a) => ExpM1Scaled(f, a, 10, 3.3219280948873622);

    private static BigInteger ExpM1Scaled(BinaryFloatFormat f, BigInteger a, int expBase, double log2Factor)
    {
        FloatParts x = f.Unpack(a);
        switch (x.Class)
        {
            case FloatClass.NaN:
                return f.Quiet(a);
            case FloatClass.Infinity:
                return x.Negative ? f.Negate(f.One) : a;
            case FloatClass.Zero:
                return a;
        }

        if (expBase == 0 && LogB(x) < -(f.Precision + 2))
        {
            return a; // e^x − 1 = x(1 + x/2 + …) rounds to x.
        }

        if (!x.Negative)
        {
            BigInteger? outside = ExpOutOfRange(f, x, log2Factor);
            if (outside is not null)
            {
                return outside.Value;
            }
        }
        else if (BigFloat.From(x).ToDouble() * log2Factor < -(f.Precision + 3))
        {
            return f.Negate(f.One); // base^x < 2^−(p+3), so the result rounds to −1.
        }

        if (expBase != 0 && IsInteger(x))
        {
            // base^n − 1 for integer n is rational: n ≥ 0 gives an integer, n < 0 gives (1 − base^|n|) / base^|n|.
            int n = (int)f.Truncate(a);
            BigInteger b = expBase;
            if (n >= 0)
            {
                return Exact(f, false, BigInteger.Pow(b, n) - 1, 0);
            }

            BigInteger d = BigInteger.Pow(b, -n);
            return f.RoundRational(true, d - 1, d, 0, Nearest);
        }

        return Ziv(f, w =>
        {
            int p = w + 64;
            BigFloat z = expBase switch
            {
                0 => BigFloat.From(x),
                2 => BigFloat.Mul(BigFloat.From(x), Ln2Value(p + 32), p + 32),
                _ => BigFloat.Mul(BigFloat.From(x), Ln10Value(p + 32), p + 32),
            };
            return ExpM1Core(z, p);
        });
    }

    // ---- Logarithms -------------------------------------------------------------------------------------------------

    private static BigInteger? LogSpecial(BinaryFloatFormat f, BigInteger a, FloatParts x)
    {
        switch (x.Class)
        {
            case FloatClass.NaN:
                return f.Quiet(a);
            case FloatClass.Zero:
                return f.NegativeInfinity;
        }

        if (x.Negative)
        {
            return f.DefaultNaN;
        }

        if (x.IsInfinity)
        {
            return a;
        }

        if (a == f.One)
        {
            return f.Zero(false);
        }

        return null;
    }

    /// <summary>log (IEEE 754-2019, 9.2).</summary>
    public static BigInteger Log(BinaryFloatFormat f, BigInteger a)
    {
        FloatParts x = f.Unpack(a);
        return LogSpecial(f, a, x) ?? Ziv(f, w => LogCore(BigFloat.From(x), w + 64));
    }

    /// <summary>log2 (IEEE 754-2019, 9.2): exact for powers of two.</summary>
    public static BigInteger Log2(BinaryFloatFormat f, BigInteger a)
    {
        FloatParts x = f.Unpack(a);
        BigInteger? special = LogSpecial(f, a, x);
        if (special is not null)
        {
            return special.Value;
        }

        (BigInteger odd, long k) = OddAndPower(x);
        if (odd.IsOne)
        {
            return f.FromInteger(k, Nearest);
        }

        return Ziv(f, w => BigFloat.Div(LogCore(BigFloat.From(x), w + 64), Ln2Value(w + 64), w + 64));
    }

    /// <summary>log10 (IEEE 754-2019, 9.2): exact for exact powers of ten.</summary>
    public static BigInteger Log10(BinaryFloatFormat f, BigInteger a)
    {
        FloatParts x = f.Unpack(a);
        BigInteger? special = LogSpecial(f, a, x);
        if (special is not null)
        {
            return special.Value;
        }

        (BigInteger odd, long k) = OddAndPower(x);
        if (k >= 1 && k <= f.Precision && odd == BigInteger.Pow(5, (int)k))
        {
            return f.FromInteger(k, Nearest);
        }

        return Ziv(f, w => BigFloat.Div(LogCore(BigFloat.From(x), w + 64), Ln10Value(w + 64), w + 64));
    }

    /// <summary>
    /// log_newBase(x), with .NET's <c>Math.Log(a, newBase)</c> special cases
    /// (<see href="https://learn.microsoft.com/en-us/dotnet/api/system.math.log"/>): NaN when newBase is 1, or when x ≠ 1
    /// and newBase is 0 or +∞; otherwise the quotient of the two logarithms, computed as one correctly rounded value.
    /// Exact when both are powers of two, or when x^(2^j) = newBase^n for small j and n (results n / 2^j, j ≤ 8).
    /// </summary>
    public static BigInteger Log(BinaryFloatFormat f, BigInteger a, BigInteger newBase)
    {
        if (f.IsNaN(a))
        {
            return f.Quiet(a);
        }

        if (f.IsNaN(newBase))
        {
            return f.Quiet(newBase);
        }

        if (newBase == f.One)
        {
            return f.DefaultNaN;
        }

        if (a != f.One && (f.IsZero(newBase) || newBase == f.PositiveInfinity))
        {
            return f.DefaultNaN;
        }

        FloatParts x = f.Unpack(a);
        FloatParts b = f.Unpack(newBase);
        if (!x.IsFinite || x.IsZero || x.Negative || !b.IsFinite || b.IsZero || b.Negative || a == f.One)
        {
            // Special operands: the quotient of the special logarithms, as .NET computes Log(a) / Log(newBase).
            return f.Divide(Log(f, a), Log(f, newBase), Nearest);
        }

        (BigInteger xo, long xk) = OddAndPower(x);
        (BigInteger bo, long bk) = OddAndPower(b);
        if (xo.IsOne && bo.IsOne)
        {
            return f.RoundRational(xk < 0 != bk < 0, BigInteger.Abs(xk), BigInteger.Abs(bk), 0, Nearest);
        }

        // A result n / 2^j that is exact or a midpoint needs x^(2^j) = newBase^n. Odd parts above 1 on both sides force
        // n > 0; n / 2^j is near ln x / ln newBase. Every other result is irrational or needs more than p + 1 bits.
        if (!xo.IsOne && !bo.IsOne)
        {
            double estimate = LogCore(BigFloat.From(x), 80).ToDouble() / LogCore(BigFloat.From(b), 80).ToDouble();
            for (int j = 0; j <= 8; j++)
            {
                double scaled = Math.Round(estimate * (1 << j));
                if (scaled < 1 || scaled > 4L * f.Precision || (1L << j) * xo.GetBitLength() > 8L * f.Precision)
                {
                    continue;
                }

                long n = (long)scaled;
                if (xk * (1L << j) == bk * n && BigInteger.Pow(xo, 1 << j) == BigInteger.Pow(bo, (int)n))
                {
                    return f.RoundRational(false, n, BigInteger.One << j, 0, Nearest);
                }
            }
        }

        return Ziv(f, w => BigFloat.Div(LogCore(BigFloat.From(x), w + 96), LogCore(BigFloat.From(b), w + 96), w + 64));
    }

    /// <summary>logp1 (IEEE 754-2019, 9.2): ln(1 + x).</summary>
    public static BigInteger LogP1(BinaryFloatFormat f, BigInteger a) => LogP1Scaled(f, a, null);

    /// <summary>log2p1 (IEEE 754-2019, 9.2): log2(1 + x).</summary>
    public static BigInteger Log2P1(BinaryFloatFormat f, BigInteger a) => LogP1Scaled(f, a, 2);

    /// <summary>log10p1 (IEEE 754-2019, 9.2): log10(1 + x).</summary>
    public static BigInteger Log10P1(BinaryFloatFormat f, BigInteger a) => LogP1Scaled(f, a, 10);

    private static BigInteger LogP1Scaled(BinaryFloatFormat f, BigInteger a, int? logBase)
    {
        FloatParts x = f.Unpack(a);
        switch (x.Class)
        {
            case FloatClass.NaN:
                return f.Quiet(a);
            case FloatClass.Zero:
                return a;
            case FloatClass.Infinity:
                return x.Negative ? f.DefaultNaN : a;
        }

        BigInteger minusOne = f.Negate(f.One);
        if (a == minusOne)
        {
            return f.NegativeInfinity;
        }

        if (x.Negative && f.Compare(a, minusOne) < 0)
        {
            return f.DefaultNaN;
        }

        if (logBase is null && LogB(x) < -(f.Precision + 2))
        {
            return a; // ln(1 + x) = x(1 − x/2 + …) rounds to x.
        }

        if (logBase is not null && LogB(x) >= -1 && LogB(x) <= f.Precision + 1)
        {
            // 1 + x exactly; an exact power of the base gives an exact result.
            BigFloat sum = BigFloat.Add(BigFloat.From(x), BigFloat.One, f.Precision + 8);
            (BigInteger odd, long k) = OddAndPower(new FloatParts(false, FloatClass.Finite, sum.M, sum.E));
            if (logBase == 2 && odd.IsOne)
            {
                return f.FromInteger(k, Nearest);
            }

            if (logBase == 10 && k >= 1 && k <= f.Precision && odd == BigInteger.Pow(5, (int)k))
            {
                return f.FromInteger(k, Nearest);
            }
        }

        return Ziv(f, w =>
        {
            int p = w + 64;
            BigFloat l = Log1PCore(BigFloat.From(x), p);
            return logBase switch
            {
                null => l,
                2 => BigFloat.Div(l, Ln2Value(p), p),
                _ => BigFloat.Div(l, Ln10Value(p), p),
            };
        });
    }

    // ---- Power and roots --------------------------------------------------------------------------------------------

    /// <summary>
    /// pow (IEEE 754-2019, 9.2 and 9.2.1), with the special cases of .NET's <c>Math.Pow</c>
    /// (<see href="https://learn.microsoft.com/en-us/dotnet/api/system.math.pow"/>). Exact and midpoint results (integer
    /// powers, and roots of perfect powers such as pow(r², 1.5) = r³) are rounded from the exact rational value.
    /// </summary>
    public static BigInteger Pow(BinaryFloatFormat f, BigInteger a, BigInteger b)
    {
        FloatParts x = f.Unpack(a);
        FloatParts y = f.Unpack(b);
        if (y.IsZero || a == f.One)
        {
            return f.One;
        }

        if (x.IsNaN || y.IsNaN)
        {
            return FirstNaN(f, a, b);
        }

        bool yOdd = IsOddInteger(y);
        if (y.IsInfinity)
        {
            if (a == f.Negate(f.One))
            {
                return f.One;
            }

            int c = f.Compare(f.Abs(a), f.One)!.Value;
            return (c < 0) == y.Negative ? f.PositiveInfinity : f.Zero(false);
        }

        if (x.IsZero)
        {
            if (y.Negative)
            {
                return yOdd ? f.Infinity(x.Negative) : f.PositiveInfinity;
            }

            return yOdd ? a : f.Zero(false);
        }

        if (x.IsInfinity)
        {
            if (x.Negative)
            {
                return y.Negative ? f.Zero(yOdd) : f.Infinity(yOdd);
            }

            return y.Negative ? f.Zero(false) : a;
        }

        if (x.Negative && !IsInteger(y))
        {
            return f.DefaultNaN;
        }

        bool negative = x.Negative && yOdd;
        if (f.Abs(a) == f.One)
        {
            return negative ? f.Negate(f.One) : f.One; // (−1)^n for integer n
        }

        BigInteger result = PowPositive(f, new FloatParts(false, FloatClass.Finite, x.Significand, x.Exponent), y);
        return negative ? f.Negate(result) : result;
    }

    private static BigInteger PowPositive(BinaryFloatFormat f, FloatParts x, FloatParts y)
    {
        (BigInteger odd, long k) = OddAndPower(x);
        (BigInteger yOdd, long yk) = OddAndPower(new FloatParts(false, FloatClass.Finite, y.Significand, y.Exponent));
        if (y.Negative)
        {
            yOdd = -yOdd;
        }

        long range = f.MaxExponent + f.Precision + 8;
        int rangeBits = (int)new BigInteger(range).GetBitLength();

        if (odd.IsOne)
        {
            // x = 2^k: x^y = 2^(k·y).
            BigFloat t = new(k * yOdd, yk);
            if (t.LogB >= rangeBits)
            {
                return t.Sign > 0 ? f.PositiveInfinity : f.Zero(false);
            }

            if (yk >= 0 || BinaryFloatFormat.TrailingZeros(BigInteger.Abs(t.M)) >= -yk)
            {
                return Exact(f, false, 1, (long)(t.M * BigInteger.Pow(2, (int)Math.Max(0, yk)) >> (int)Math.Max(0, -yk)));
            }

            return Ziv(f, w => ExpCore(BigFloat.Mul(t, Ln2Value(w + 96), w + 96), w + 64));
        }

        // Exact rational results: y = n / 2^j with x a perfect 2^j-th power (j = 0 for integer y).
        long j = yk >= 0 ? 0 : -yk;
        if (j <= 62 && (1L << (int)Math.Min(j, 62)) <= 2L * f.Precision)
        {
            long rootDegree = 1L << (int)j;
            BigInteger root = IntegerRoot(odd, rootDegree);
            if (BigInteger.Pow(root, (int)rootDegree) == odd && (k % rootDegree) == 0)
            {
                BigInteger n = yk >= 0 ? yOdd << (int)yk : yOdd;
                long baseK = k / rootDegree;
                BigInteger absN = BigInteger.Abs(n);
                if (absN.GetBitLength() < 31 && (long)absN * root.GetBitLength() <= (2L * f.Precision) + 64)
                {
                    BigInteger power = BigInteger.Pow(root, (int)absN);
                    BigInteger exponent = baseK * n;
                    if (BigInteger.Abs(exponent) < range * 4)
                    {
                        return n.Sign > 0
                            ? Exact(f, false, power, (long)exponent)
                            : f.RoundRational(false, BigInteger.One, power, (long)exponent, Nearest);
                    }
                }
            }
        }

        // Range: |y·log2 x| far outside the format overflows or underflows.
        BigFloat lnX = LogCore(BigFloat.From(x), 80);
        BigFloat yv = BigFloat.From(y);
        if (lnX.LogB + yv.LogB > rangeBits + 1)
        {
            return (lnX.Sign > 0) == !y.Negative ? f.PositiveInfinity : f.Zero(false);
        }

        double t2 = lnX.ToDouble() * yv.ToDouble() / Ln2Double;
        if (t2 > f.MaxExponent + 1.5)
        {
            return f.PositiveInfinity;
        }

        if (t2 < f.MinQuantumExponent - 2.5)
        {
            return f.Zero(false);
        }

        return Ziv(f, w =>
        {
            int p = w + 64 + 32 + (int)Math.Max(0, lnX.LogB + yv.LogB);
            BigFloat z = BigFloat.Mul(LogCore(BigFloat.From(x), p), yv, p);
            return ExpCore(z, w + 64);
        });
    }

    /// <summary>
    /// rootn (IEEE 754-2019, 9.2 and 9.2.1): x^(1/n), computed exactly with an integer n-th root and a sticky bit, so it is
    /// correctly rounded. For |n| larger than 4(p + 8), where the exact method's integers would be very wide, a result
    /// that is not an exact power of two is computed as e^(ln x / n) with Ziv's strategy.
    /// </summary>
    public static BigInteger RootN(BinaryFloatFormat f, BigInteger a, int n)
    {
        FloatParts x = f.Unpack(a);
        if (x.IsNaN)
        {
            return f.Quiet(a);
        }

        if (n == 0)
        {
            return f.DefaultNaN;
        }

        bool even = (n & 1) == 0;
        if (x.IsZero)
        {
            if (n < 0)
            {
                return even ? f.PositiveInfinity : f.Infinity(x.Negative);
            }

            return even ? f.Zero(false) : a;
        }

        if (x.Negative && even)
        {
            return f.DefaultNaN;
        }

        if (x.IsInfinity)
        {
            return n > 0 ? a : f.Zero(x.Negative);
        }

        if (n == 1)
        {
            return a;
        }

        if (n == -1)
        {
            return f.Divide(f.One, a, Nearest);
        }

        long count = Math.Abs((long)n);
        bool negative = x.Negative;
        BigInteger m = x.Significand;
        long e = x.Exponent;

        if (count > 4L * (f.Precision + 8))
        {
            (BigInteger odd, long k) = OddAndPower(x);
            if (odd.IsOne && k % count == 0)
            {
                return Exact(f, negative, 1, n > 0 ? k / count : -k / count);
            }

            FloatParts magnitude = new(false, FloatClass.Finite, m, e);
            return ZivSigned(f, negative, w =>
            {
                int p = w + 64 + 32;
                BigFloat z = BigFloat.Div(LogCore(BigFloat.From(magnitude), p), BigFloat.FromInt(n), p);
                return ExpCore(z, w + 64);
            });
        }

        long q = FloorDiv(e, count);
        long rem = e - (q * count);
        BigInteger mm = m << (int)rem;
        long target = count * (f.Precision + 3);
        if (n > 0)
        {
            long s = Math.Max(0, (target - mm.GetBitLength() + count - 1) / count);
            BigInteger value = mm << (int)(count * s);
            BigInteger root = IntegerRoot(value, count);
            bool exact = BigInteger.Pow(root, (int)count) == value;
            return f.Round(negative, root, q - s, !exact, Nearest);
        }
        else
        {
            long s = (target + mm.GetBitLength() + count - 1) / count;
            BigInteger value = BigInteger.DivRem(BigInteger.One << (int)(count * s), mm, out BigInteger r);
            BigInteger root = IntegerRoot(value, count);
            bool exact = r.IsZero && BigInteger.Pow(root, (int)count) == value;
            return f.Round(negative, root, -q - s, !exact, Nearest);
        }
    }

    /// <summary>The cube root, rootn(x, 3); correctly rounded.</summary>
    public static BigInteger Cbrt(BinaryFloatFormat f, BigInteger a) => RootN(f, a, 3);

    /// <summary>
    /// hypot (IEEE 754-2019, 9.2): √(x² + y²) computed exactly, correctly rounded. Either operand infinite gives +∞ even
    /// when the other is a NaN (9.2.1).
    /// </summary>
    public static BigInteger Hypot(BinaryFloatFormat f, BigInteger a, BigInteger b)
    {
        if (f.IsInfinity(a) || f.IsInfinity(b))
        {
            return f.PositiveInfinity;
        }

        if (f.IsNaN(a) || f.IsNaN(b))
        {
            return FirstNaN(f, a, b);
        }

        FloatParts x = f.Unpack(f.Abs(a));
        FloatParts y = f.Unpack(f.Abs(b));
        if (x.IsZero)
        {
            return f.Abs(b);
        }

        if (y.IsZero)
        {
            return f.Abs(a);
        }

        long lx = LogB(x);
        long ly = LogB(y);
        if (Math.Abs(lx - ly) > f.Precision + 2)
        {
            // √(big² + small²) = big·(1 + δ) with δ < 2^−(2p+4): rounds to big.
            return lx > ly ? f.Abs(a) : f.Abs(b);
        }

        long e = Math.Min(x.Exponent, y.Exponent);
        BigInteger xs = x.Significand << (int)(x.Exponent - e);
        BigInteger ys = y.Significand << (int)(y.Exponent - e);
        BigInteger sum = (xs * xs) + (ys * ys); // value = sum × 2^(2e)
        long shift = Math.Max(0, (f.Precision + 3) - (sum.GetBitLength() / 2));
        BigInteger scaled = sum << (int)(2 * shift);
        BigInteger root = BinaryFloatFormat.IntegerSqrt(scaled);
        return f.Round(false, root, e - shift, root * root != scaled, Nearest);
    }

    /// <summary>rSqrt (IEEE 754-2019, 9.2): 1/√x computed exactly, correctly rounded; rSqrt(±0) is ±∞.</summary>
    public static BigInteger ReciprocalSqrt(BinaryFloatFormat f, BigInteger a)
    {
        FloatParts x = f.Unpack(a);
        switch (x.Class)
        {
            case FloatClass.NaN:
                return f.Quiet(a);
            case FloatClass.Zero:
                return f.Infinity(x.Negative);
        }

        if (x.Negative)
        {
            return f.DefaultNaN;
        }

        if (x.IsInfinity)
        {
            return f.Zero(false);
        }

        BigInteger m = x.Significand;
        long e = x.Exponent;
        if ((e & 1) != 0)
        {
            m <<= 1;
            e--;
        }

        long s = f.Precision + 3 + ((m.GetBitLength() + 1) / 2);
        BigInteger value = BigInteger.DivRem(BigInteger.One << (int)(2 * s), m, out BigInteger r);
        BigInteger root = BinaryFloatFormat.IntegerSqrt(value);
        return f.Round(false, root, (-e / 2) - s, !r.IsZero || root * root != value, Nearest);
    }

    // ---- Trigonometric ----------------------------------------------------------------------------------------------

    private enum Trig
    {
        Sin,
        Cos,
        Tan,
    }

    private static BigFloat TrigKernel(BigFloat x, Trig which, int precision)
    {
        (int quadrant, BigFloat r) = ReduceHalfPi(x, precision);
        (BigFloat sin, BigFloat cos) = SinCos(r, precision);
        return which switch
        {
            Trig.Sin => quadrant switch { 0 => sin, 1 => cos, 2 => sin.Negate(), _ => cos.Negate() },
            Trig.Cos => quadrant switch { 0 => cos, 1 => sin.Negate(), 2 => cos.Negate(), _ => sin },
            _ => (quadrant & 1) == 0 ? BigFloat.Div(sin, cos, precision) : BigFloat.Div(cos, sin, precision).Negate(),
        };
    }

    private static BigInteger TrigFunction(BinaryFloatFormat f, BigInteger a, Trig which)
    {
        FloatParts x = f.Unpack(a);
        switch (x.Class)
        {
            case FloatClass.NaN:
                return f.Quiet(a);
            case FloatClass.Infinity:
                return f.DefaultNaN;
            case FloatClass.Zero:
                return which == Trig.Cos ? f.One : a;
        }

        if (IsTinyForOddFunction(f, x))
        {
            return which == Trig.Cos ? f.One : a;
        }

        return Ziv(f, w => TrigKernel(BigFloat.From(x), which, w + 64));
    }

    /// <summary>sin (IEEE 754-2019, 9.2), with exact argument reduction modulo π/2.</summary>
    public static BigInteger Sin(BinaryFloatFormat f, BigInteger a) => TrigFunction(f, a, Trig.Sin);

    /// <summary>cos (IEEE 754-2019, 9.2).</summary>
    public static BigInteger Cos(BinaryFloatFormat f, BigInteger a) => TrigFunction(f, a, Trig.Cos);

    /// <summary>tan (IEEE 754-2019, 9.2).</summary>
    public static BigInteger Tan(BinaryFloatFormat f, BigInteger a) => TrigFunction(f, a, Trig.Tan);

    /// <summary>x mod 2^bits for |x| as an exact fraction num × 2^e with num &lt; 2^(bits − e), or 0 when e ≥ bits.</summary>
    private static (BigInteger Num, long E) AbsModPowerOfTwo(FloatParts x, int bits)
    {
        if (x.Exponent >= bits)
        {
            return (BigInteger.Zero, 0);
        }

        long width = bits - x.Exponent;
        BigInteger num = width >= x.Significand.GetBitLength() ? x.Significand : x.Significand & ((BigInteger.One << (int)width) - 1);
        return (num, x.Exponent);
    }

    /// <summary>Compares num × 2^e with c × 2^−2 (c a small integer).</summary>
    private static int CompareQuarters(BigInteger num, long e, int c)
    {
        // num·2^e vs c·2^−2  ⇔  num·2^(e+2) vs c.
        long shift = e + 2;
        return shift >= 0 ? (num << (int)shift).CompareTo(c) : num.CompareTo((BigInteger)c << (int)-shift);
    }

    private static BigFloat Quarters(int c, long e) => new((BigInteger)c << (int)Math.Max(0, -e - 2), Math.Min(-2, e));

    /// <summary>sin(π·t) or cos(π·t) for an exact t with 0 &lt; t ≤ 1/4 · 2 (uses sin for t ≤ 1/4, cos(π(1/2 − t)) beyond).</summary>
    private static BigFloat SinPiKernel(BigFloat t, bool cosine, int precision)
    {
        int p = precision + 16;
        BigFloat angle = BigFloat.Mul(PiValue(p + 8), t, p + 8);
        (BigFloat sin, BigFloat cos) = SinCos(angle, p);
        return cosine ? cos : sin;
    }

    /// <summary>sinPi (IEEE 754-2019, 9.2): sin(π·x), exact at multiples of ½; sinPi(+n) = +0 and sinPi(−n) = −0 (9.2.1).</summary>
    public static BigInteger SinPi(BinaryFloatFormat f, BigInteger a)
    {
        FloatParts x = f.Unpack(a);
        switch (x.Class)
        {
            case FloatClass.NaN:
                return f.Quiet(a);
            case FloatClass.Infinity:
                return f.DefaultNaN;
            case FloatClass.Zero:
                return a;
        }

        (BigInteger num, long e) = AbsModPowerOfTwo(x, 1); // r = |x| mod 2 = num·2^e
        bool negative = x.Negative;
        if (num.IsZero || CompareQuarters(num, e, 4) == 0)
        {
            return f.Zero(x.Negative);
        }

        if (CompareQuarters(num, e, 4) > 0)
        {
            // sin(π(1 + s)) = −sin(πs).
            num -= BigInteger.One << (int)-e;
            negative = !negative;
        }

        int vsHalf = CompareQuarters(num, e, 2);
        if (vsHalf == 0)
        {
            return negative ? f.Negate(f.One) : f.One;
        }

        BigFloat r = new(num, e);
        if (vsHalf > 0)
        {
            r = BigFloat.Sub(BigFloat.One, r, int.MaxValue / 4); // sin(π(1 − r)) = sin(πr)
        }

        BigFloat t = r;
        bool useCos = CompareQuarters(t.M, t.E, 1) > 0;
        if (useCos)
        {
            t = BigFloat.Sub(new BigFloat(1, -1), t, int.MaxValue / 4);
        }

        return ZivSigned(f, negative, w => SinPiKernel(t, useCos, w + 64));
    }

    /// <summary>cosPi (IEEE 754-2019, 9.2): cos(π·x), exact at multiples of ½; cosPi(n + ½) = +0 (9.2.1).</summary>
    public static BigInteger CosPi(BinaryFloatFormat f, BigInteger a)
    {
        FloatParts x = f.Unpack(a);
        switch (x.Class)
        {
            case FloatClass.NaN:
                return f.Quiet(a);
            case FloatClass.Infinity:
                return f.DefaultNaN;
            case FloatClass.Zero:
                return f.One;
        }

        (BigInteger num, long e) = AbsModPowerOfTwo(x, 1);
        if (CompareQuarters(num, e, 4) > 0)
        {
            num = (BigInteger.One << (int)(1 - e)) - num; // cos(π(2 − r)) = cos(πr)
        }

        if (num.IsZero)
        {
            return f.One;
        }

        int vsOne = CompareQuarters(num, e, 4);
        if (vsOne == 0)
        {
            return f.Negate(f.One);
        }

        int vsHalf = CompareQuarters(num, e, 2);
        if (vsHalf == 0)
        {
            return f.Zero(false);
        }

        bool negative = false;
        BigFloat r = new(num, e);
        if (vsHalf > 0)
        {
            r = BigFloat.Sub(BigFloat.One, r, int.MaxValue / 4); // cos(π(1 − r)) = −cos(πr)
            negative = true;
        }

        bool useSin = CompareQuarters(r.M, r.E, 1) > 0;
        BigFloat t = useSin ? BigFloat.Sub(new BigFloat(1, -1), r, int.MaxValue / 4) : r;
        return ZivSigned(f, negative, w => SinPiKernel(t, !useSin, w + 64));
    }

    /// <summary>
    /// tanPi (IEEE 754-2019, 9.2): tan(π·x). Exact at multiples of ¼. By 9.2.1, tanPi(n) is +0 for positive even and
    /// negative odd n and −0 for positive odd and negative even n; tanPi(n + ½) is +∞ for even n and −∞ for odd n.
    /// </summary>
    public static BigInteger TanPi(BinaryFloatFormat f, BigInteger a)
    {
        FloatParts x = f.Unpack(a);
        switch (x.Class)
        {
            case FloatClass.NaN:
                return f.Quiet(a);
            case FloatClass.Infinity:
                return f.DefaultNaN;
            case FloatClass.Zero:
                return a;
        }

        (BigInteger num, long e) = AbsModPowerOfTwo(x, 1); // |x| mod 2
        bool oddPart = CompareQuarters(num, e, 4) >= 0; // floor(|x|) is odd
        if (oddPart)
        {
            num -= BigInteger.One << (int)-e;
        }

        // Now r = |x| mod 1.
        if (num.IsZero)
        {
            return f.Zero(x.Negative != oddPart);
        }

        int vsHalf = CompareQuarters(num, e, 2);
        if (vsHalf == 0)
        {
            // x = n + ½ with n = floor(x): for x > 0, n = floor(|x|); for x < 0, n = −floor(|x|) − 1.
            bool nOdd = x.Negative ? !oddPart : oddPart;
            return nOdd ? f.NegativeInfinity : f.PositiveInfinity;
        }

        bool negative = x.Negative;
        BigFloat t = new(num, e);
        if (vsHalf > 0)
        {
            t = BigFloat.Sub(BigFloat.One, t, int.MaxValue / 4); // tan(π(1 − t)) = −tan(πt)
            negative = !negative;
        }

        int vsQuarter = CompareQuarters(t.M, t.E, 1);
        if (vsQuarter == 0)
        {
            return negative ? f.Negate(f.One) : f.One;
        }

        bool reciprocal = vsQuarter > 0;
        BigFloat u = reciprocal ? BigFloat.Sub(new BigFloat(1, -1), t, int.MaxValue / 4) : t;
        return ZivSigned(f, negative, w =>
        {
            int p = w + 64;
            BigFloat sin = SinPiKernel(u, false, p);
            BigFloat cos = SinPiKernel(u, true, p);
            return reciprocal ? BigFloat.Div(cos, sin, p) : BigFloat.Div(sin, cos, p);
        });
    }

    // ---- Inverse trigonometric ----------------------------------------------------------------------------------------

    private static BigFloat AsinKernel(FloatParts x, int precision)
    {
        // asin x = atan(x / √(1 − x²)); 1 − x² is exact.
        int p = precision + 16;
        if (LogB(x) < -(p / 2) - 2)
        {
            return BigFloat.From(x); // asin x = x(1 + x²/6 + …)
        }

        long e = x.Exponent;
        BigInteger d = (BigInteger.One << (int)(-2 * e)) - (x.Significand * x.Significand);
        BigFloat root = BigFloat.Sqrt(new BigFloat(d, 2 * e), p);
        return AtanCore(BigFloat.Div(BigFloat.From(x), root, p), p);
    }

    private static BigFloat AcosKernel(FloatParts x, int precision)
    {
        // acos x = 2·atan(√((1 − x)/(1 + x))); 1 − x and 1 + x are exact.
        int p = precision + 16;
        BigFloat xv = BigFloat.From(x);
        BigFloat oneMinus = BigFloat.Sub(BigFloat.One, xv, p + 72); // exact when it cancels
        BigFloat onePlus = BigFloat.Add(BigFloat.One, xv, p + 72);
        BigFloat ratio = BigFloat.Sqrt(BigFloat.Div(oneMinus, onePlus, p + 8), p + 8);
        return AtanCore(ratio, p).ScaleB(1);
    }

    private static BigFloat DivPi(BigFloat value, int precision) => BigFloat.Div(value, PiValue(precision + 16), precision + 16);

    /// <summary>asin (IEEE 754-2019, 9.2).</summary>
    public static BigInteger Asin(BinaryFloatFormat f, BigInteger a) => InverseSine(f, a, pi: false);

    /// <summary>asinPi (IEEE 754-2019, 9.2): asin(x)/π, exact at 0 and ±1.</summary>
    public static BigInteger AsinPi(BinaryFloatFormat f, BigInteger a) => InverseSine(f, a, pi: true);

    private static BigInteger InverseSine(BinaryFloatFormat f, BigInteger a, bool pi)
    {
        FloatParts x = f.Unpack(a);
        switch (x.Class)
        {
            case FloatClass.NaN:
                return f.Quiet(a);
            case FloatClass.Infinity:
                return f.DefaultNaN;
            case FloatClass.Zero:
                return a;
        }

        int c = f.Compare(f.Abs(a), f.One)!.Value;
        if (c > 0)
        {
            return f.DefaultNaN;
        }

        if (c == 0)
        {
            return pi ? Half(f, x.Negative) : ZivSigned(f, x.Negative, w => PiValue(w + 64).ScaleB(-1));
        }

        if (!pi && IsTinyForOddFunction(f, x))
        {
            return a;
        }

        return Ziv(f, w => pi ? DivPi(AsinKernel(x, w + 64), w + 64) : AsinKernel(x, w + 64));
    }

    /// <summary>acos (IEEE 754-2019, 9.2).</summary>
    public static BigInteger Acos(BinaryFloatFormat f, BigInteger a) => InverseCosine(f, a, pi: false);

    /// <summary>acosPi (IEEE 754-2019, 9.2): acos(x)/π, exact at −1, 0 and 1.</summary>
    public static BigInteger AcosPi(BinaryFloatFormat f, BigInteger a) => InverseCosine(f, a, pi: true);

    private static BigInteger InverseCosine(BinaryFloatFormat f, BigInteger a, bool pi)
    {
        FloatParts x = f.Unpack(a);
        switch (x.Class)
        {
            case FloatClass.NaN:
                return f.Quiet(a);
            case FloatClass.Infinity:
                return f.DefaultNaN;
            case FloatClass.Zero:
                return pi ? Half(f, false) : Ziv(f, w => PiValue(w + 64).ScaleB(-1));
        }

        int c = f.Compare(f.Abs(a), f.One)!.Value;
        if (c > 0)
        {
            return f.DefaultNaN;
        }

        if (c == 0)
        {
            if (!x.Negative)
            {
                return f.Zero(false);
            }

            return pi ? f.One : Pi(f);
        }

        return Ziv(f, w => pi ? DivPi(AcosKernel(x, w + 64), w + 64) : AcosKernel(x, w + 64));
    }

    /// <summary>atan (IEEE 754-2019, 9.2).</summary>
    public static BigInteger Atan(BinaryFloatFormat f, BigInteger a) => InverseTangent(f, a, pi: false);

    /// <summary>atanPi (IEEE 754-2019, 9.2): atan(x)/π, exact at 0, ±1 (±¼) and ±∞ (±½).</summary>
    public static BigInteger AtanPi(BinaryFloatFormat f, BigInteger a) => InverseTangent(f, a, pi: true);

    private static BigInteger InverseTangent(BinaryFloatFormat f, BigInteger a, bool pi)
    {
        FloatParts x = f.Unpack(a);
        switch (x.Class)
        {
            case FloatClass.NaN:
                return f.Quiet(a);
            case FloatClass.Infinity:
                return pi ? Half(f, x.Negative) : ZivSigned(f, x.Negative, w => PiValue(w + 64).ScaleB(-1));
            case FloatClass.Zero:
                return a;
        }

        if (f.Abs(a) == f.One)
        {
            return pi ? Quarter(f, x.Negative) : ZivSigned(f, x.Negative, w => PiValue(w + 64).ScaleB(-2));
        }

        if (!pi && IsTinyForOddFunction(f, x))
        {
            return a;
        }

        return Ziv(f, w => pi ? DivPi(AtanCore(BigFloat.From(x), w + 64), w + 64) : AtanCore(BigFloat.From(x), w + 64));
    }

    /// <summary>atan2 (IEEE 754-2019, 9.2 and 9.2.1), the special cases as .NET's <c>Math.Atan2</c>.</summary>
    public static BigInteger Atan2(BinaryFloatFormat f, BigInteger y, BigInteger x) => Atan2Core(f, y, x, pi: false);

    /// <summary>atan2Pi (IEEE 754-2019, 9.2): atan2(y, x)/π, exact where the angle is a multiple of π/4.</summary>
    public static BigInteger Atan2Pi(BinaryFloatFormat f, BigInteger y, BigInteger x) => Atan2Core(f, y, x, pi: true);

    private static BigInteger Atan2Core(BinaryFloatFormat f, BigInteger yb, BigInteger xb, bool pi)
    {
        if (f.IsNaN(yb) || f.IsNaN(xb))
        {
            return FirstNaN(f, yb, xb);
        }

        FloatParts y = f.Unpack(yb);
        FloatParts x = f.Unpack(xb);
        bool negative = y.Negative;

        // Angles that are multiples of π/4: quarters (0 to 4) of π.
        int? quarters = null;
        if (y.IsZero)
        {
            quarters = x.Negative ? 4 : 0;
        }
        else if (x.IsZero)
        {
            quarters = 2;
        }
        else if (x.IsInfinity && y.IsInfinity)
        {
            quarters = x.Negative ? 3 : 1;
        }
        else if (x.IsInfinity)
        {
            quarters = x.Negative ? 4 : 0;
        }
        else if (y.IsInfinity)
        {
            quarters = 2;
        }
        else if (pi && f.Abs(yb) == f.Abs(xb))
        {
            quarters = x.Negative ? 3 : 1;
        }

        if (quarters is int q)
        {
            if (q == 0)
            {
                return f.Zero(negative);
            }

            if (pi)
            {
                return Exact(f, negative, q, -2);
            }

            return ZivSigned(f, negative, w => BigFloat.Mul(PiValue(w + 64), new BigFloat(q, -2), w + 64));
        }

        FloatParts ay = new(false, FloatClass.Finite, y.Significand, y.Exponent);
        FloatParts ax = new(false, FloatClass.Finite, x.Significand, x.Exponent);
        bool xNegative = x.Negative;
        return ZivSigned(f, negative, w =>
        {
            int p = w + 64 + 16;
            BigFloat angle = AtanCore(BigFloat.Div(BigFloat.From(ay), BigFloat.From(ax), p + 8), p);
            if (xNegative)
            {
                angle = BigFloat.Sub(PiValue(p + 8), angle, p);
            }

            return pi ? DivPi(angle, p) : angle;
        });
    }

    // ---- Hyperbolic ---------------------------------------------------------------------------------------------------

    private static BigFloat SinhCosh(BigFloat ax, bool cosh, int precision)
    {
        int p = precision + 16;
        if (!cosh && ax.LogB < 0)
        {
            // sinh by its series for |x| < 1 (no cancellation).
            int f = p + 16 + (int)Math.Max(0, -ax.LogB);
            BigInteger x = ax.ToFixed(f);
            BigInteger x2 = (x * x) >> f;
            BigInteger term = x;
            BigInteger sum = x;
            for (int k = 1; ; k++)
            {
                term = ((term * x2) >> f) / ((2 * k) * ((2 * k) + 1));
                if (term.IsZero)
                {
                    break;
                }

                sum += term;
            }

            return new BigFloat(sum, -f);
        }

        BigFloat exp = ExpCore(ax, p + 8);
        if (ax.ToDouble() > (p + 8) * Ln2Double / 2)
        {
            return exp.ScaleB(-1); // e^−x is below the error bound.
        }

        BigFloat inverse = BigFloat.Div(BigFloat.One, exp, p + 8);
        return (cosh ? BigFloat.Add(exp, inverse, p) : BigFloat.Sub(exp, inverse, p)).ScaleB(-1);
    }

    /// <summary>sinh (IEEE 754-2019, 9.2).</summary>
    public static BigInteger Sinh(BinaryFloatFormat f, BigInteger a) => Hyperbolic(f, a, cosh: false);

    /// <summary>cosh (IEEE 754-2019, 9.2).</summary>
    public static BigInteger Cosh(BinaryFloatFormat f, BigInteger a) => Hyperbolic(f, a, cosh: true);

    private static BigInteger Hyperbolic(BinaryFloatFormat f, BigInteger a, bool cosh)
    {
        FloatParts x = f.Unpack(a);
        switch (x.Class)
        {
            case FloatClass.NaN:
                return f.Quiet(a);
            case FloatClass.Infinity:
                return cosh ? f.PositiveInfinity : a;
            case FloatClass.Zero:
                return cosh ? f.One : a;
        }

        if (IsTinyForOddFunction(f, x))
        {
            return cosh ? f.One : a;
        }

        FloatParts ax = new(false, FloatClass.Finite, x.Significand, x.Exponent);
        // e^|x| / 2 > 2^(emax + 1.5) overflows.
        if (LogB(ax) >= new BigInteger(f.MaxExponent + f.Precision + 8).GetBitLength()
            || (BigFloat.From(ax).ToDouble() * 1.4426950408889634) - 1 > f.MaxExponent + 1.5)
        {
            return cosh ? f.PositiveInfinity : f.Infinity(x.Negative);
        }

        return ZivSigned(f, !cosh && x.Negative, w => SinhCosh(BigFloat.From(ax), cosh, w + 64));
    }

    /// <summary>tanh (IEEE 754-2019, 9.2).</summary>
    public static BigInteger Tanh(BinaryFloatFormat f, BigInteger a)
    {
        FloatParts x = f.Unpack(a);
        switch (x.Class)
        {
            case FloatClass.NaN:
                return f.Quiet(a);
            case FloatClass.Infinity:
                return x.Negative ? f.Negate(f.One) : f.One;
            case FloatClass.Zero:
                return a;
        }

        if (IsTinyForOddFunction(f, x))
        {
            return a;
        }

        FloatParts ax = new(false, FloatClass.Finite, x.Significand, x.Exponent);
        if (LogB(ax) > 30 || BigFloat.From(ax).ToDouble() * 2 * 1.4426950408889634 > f.Precision + 4)
        {
            // 1 − tanh|x| < 2e^(−2|x|) < 2^−(p+3): rounds to ±1.
            return x.Negative ? f.Negate(f.One) : f.One;
        }

        return ZivSigned(f, x.Negative, w =>
        {
            int p = w + 64 + 16;
            BigFloat t = ExpM1Core(BigFloat.From(ax).ScaleB(1), p);
            return BigFloat.Div(t, BigFloat.Add(t, BigFloat.FromInt(2), p), p);
        });
    }

    /// <summary>asinh (IEEE 754-2019, 9.2): ln(|x| + √(x² + 1)) computed as log1p(|x| + x²/(1 + √(1 + x²))).</summary>
    public static BigInteger Asinh(BinaryFloatFormat f, BigInteger a)
    {
        FloatParts x = f.Unpack(a);
        switch (x.Class)
        {
            case FloatClass.NaN:
                return f.Quiet(a);
            case FloatClass.Infinity:
            case FloatClass.Zero:
                return a;
        }

        if (IsTinyForOddFunction(f, x))
        {
            return a;
        }

        BigFloat ax = BigFloat.From(new FloatParts(false, FloatClass.Finite, x.Significand, x.Exponent));
        return ZivSigned(f, x.Negative, w =>
        {
            int p = w + 64 + 16;
            BigFloat square = BigFloat.Mul(ax, ax, p);
            BigFloat root = BigFloat.Sqrt(BigFloat.Add(BigFloat.One, square, p), p);
            BigFloat t = BigFloat.Add(ax, BigFloat.Div(square, BigFloat.Add(BigFloat.One, root, p), p), p);
            return Log1PCore(t, p);
        });
    }

    /// <summary>acosh (IEEE 754-2019, 9.2): log1p((x − 1) + √((x − 1)(x + 1))), with x − 1 and x + 1 exact near 1.</summary>
    public static BigInteger Acosh(BinaryFloatFormat f, BigInteger a)
    {
        FloatParts x = f.Unpack(a);
        if (x.IsNaN)
        {
            return f.Quiet(a);
        }

        int? c = f.Compare(a, f.One);
        if (c < 0)
        {
            return f.DefaultNaN;
        }

        if (c == 0)
        {
            return f.Zero(false);
        }

        if (x.IsInfinity)
        {
            return a;
        }

        return Ziv(f, w =>
        {
            int p = w + 64 + 16;
            BigFloat xv = BigFloat.From(x);
            BigFloat minus = BigFloat.Sub(xv, BigFloat.One, p + 64);
            BigFloat plus = BigFloat.Add(xv, BigFloat.One, p + 64);
            BigFloat t = BigFloat.Add(minus, BigFloat.Sqrt(BigFloat.Mul(minus, plus, p), p), p);
            return Log1PCore(t, p);
        });
    }

    /// <summary>atanh (IEEE 754-2019, 9.2): ½·log1p(2|x|/(1 − |x|)), 1 − |x| exact; atanh(±1) is ±∞.</summary>
    public static BigInteger Atanh(BinaryFloatFormat f, BigInteger a)
    {
        FloatParts x = f.Unpack(a);
        switch (x.Class)
        {
            case FloatClass.NaN:
                return f.Quiet(a);
            case FloatClass.Infinity:
                return f.DefaultNaN;
            case FloatClass.Zero:
                return a;
        }

        int c = f.Compare(f.Abs(a), f.One)!.Value;
        if (c > 0)
        {
            return f.DefaultNaN;
        }

        if (c == 0)
        {
            return f.Infinity(x.Negative);
        }

        if (IsTinyForOddFunction(f, x))
        {
            return a;
        }

        BigFloat ax = BigFloat.From(new FloatParts(false, FloatClass.Finite, x.Significand, x.Exponent));
        return ZivSigned(f, x.Negative, w =>
        {
            int p = w + 64 + 16;
            BigFloat oneMinus = BigFloat.Sub(BigFloat.One, ax, p + 72); // exact when it cancels
            BigFloat t = BigFloat.Div(ax.ScaleB(1), oneMinus, p);
            return Log1PCore(t, p).ScaleB(-1);
        });
    }

    // ---- Angle conversions -------------------------------------------------------------------------------------------

    /// <summary>x × π/180, correctly rounded as one operation.</summary>
    public static BigInteger DegreesToRadians(BinaryFloatFormat f, BigInteger a) => AngleConversion(f, a, toRadians: true);

    /// <summary>x × 180/π, correctly rounded as one operation.</summary>
    public static BigInteger RadiansToDegrees(BinaryFloatFormat f, BigInteger a) => AngleConversion(f, a, toRadians: false);

    private static BigInteger AngleConversion(BinaryFloatFormat f, BigInteger a, bool toRadians)
    {
        FloatParts x = f.Unpack(a);
        if (x.IsNaN)
        {
            return f.Quiet(a);
        }

        if (!x.IsFinite || x.IsZero)
        {
            return a;
        }

        return Ziv(f, w =>
        {
            int p = w + 64;
            BigFloat factor = toRadians
                ? BigFloat.Div(PiValue(p + 8), BigFloat.FromInt(180), p + 8)
                : BigFloat.Div(BigFloat.FromInt(180), PiValue(p + 8), p + 8);
            return BigFloat.Mul(BigFloat.From(x), factor, p);
        });
    }
}
