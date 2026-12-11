using System.Numerics;

namespace Crossdock.Infrastructure.Types;

/// <summary>
/// An exact binary number <c>M × 2^E</c> used as a working value by <see cref="BinaryFloatMath"/>. Operations that cannot
/// be exact truncate toward zero to a stated number of significant bits, so each adds a relative error below
/// <c>2^(1 − precision)</c>.
/// </summary>
internal readonly struct BigFloat
{
    public BigFloat(BigInteger m, long e)
    {
        M = m;
        E = e;
    }

    public BigInteger M { get; }

    public long E { get; }

    public bool IsZero => M.IsZero;

    public int Sign => M.Sign;

    public static BigFloat One => new(BigInteger.One, 0);

    /// <summary>The exponent of the leading bit (M must be non-zero).</summary>
    public long LogB => E + BigInteger.Abs(M).GetBitLength() - 1;

    public static BigFloat From(FloatParts x) => new(x.Negative ? -x.Significand : x.Significand, x.Exponent);

    public static BigFloat FromInt(long value) => new(value, 0);

    public BigFloat Negate() => new(-M, E);

    public BigFloat Abs() => new(BigInteger.Abs(M), E);

    public BigFloat ScaleB(long n) => new(M, E + n);

    public static BigFloat Truncate(BigFloat x, int precision)
    {
        long length = BigInteger.Abs(x.M).GetBitLength();
        if (length <= precision)
        {
            return x;
        }

        int shift = (int)(length - precision);
        BigInteger magnitude = BigInteger.Abs(x.M) >> shift;
        return new BigFloat(x.M.Sign < 0 ? -magnitude : magnitude, x.E + shift);
    }

    public static BigFloat Mul(BigFloat a, BigFloat b, int precision) => Truncate(new BigFloat(a.M * b.M, a.E + b.E), precision);

    public static BigFloat Div(BigFloat a, BigFloat b, int precision)
    {
        if (b.IsZero)
        {
            throw new DivideByZeroException();
        }

        if (a.IsZero)
        {
            return a;
        }

        long shift = Math.Max(0, precision + 2 + BigInteger.Abs(b.M).GetBitLength() - BigInteger.Abs(a.M).GetBitLength());
        BigInteger q = (BigInteger.Abs(a.M) << (int)shift) / BigInteger.Abs(b.M);
        if (a.M.Sign != b.M.Sign)
        {
            q = -q;
        }

        return Truncate(new BigFloat(q, a.E - b.E - shift), precision);
    }

    /// <summary>a + b, exact before truncation; an addend more than precision + 4 bits below the other only perturbs the last bits, so it is dropped.</summary>
    public static BigFloat Add(BigFloat a, BigFloat b, int precision)
    {
        if (a.IsZero)
        {
            return Truncate(b, precision);
        }

        if (b.IsZero)
        {
            return Truncate(a, precision);
        }

        long ta = a.LogB;
        long tb = b.LogB;
        if (ta < tb - precision - 4)
        {
            return Truncate(b, precision);
        }

        if (tb < ta - precision - 4)
        {
            return Truncate(a, precision);
        }

        long e = Math.Min(a.E, b.E);
        BigInteger sum = (a.M << (int)(a.E - e)) + (b.M << (int)(b.E - e));
        return Truncate(new BigFloat(sum, e), precision);
    }

    public static BigFloat Sub(BigFloat a, BigFloat b, int precision) => Add(a, b.Negate(), precision);

    public static BigFloat Sqrt(BigFloat a, int precision)
    {
        if (a.Sign < 0)
        {
            throw new ArgumentOutOfRangeException(nameof(a));
        }

        if (a.IsZero)
        {
            return a;
        }

        BigInteger m = a.M;
        long e = a.E;
        if ((e & 1) != 0)
        {
            m <<= 1;
            e--;
        }

        long s = Math.Max(0, ((2L * precision) + 4 - m.GetBitLength() + 1) / 2);
        m <<= (int)(2 * s);
        e -= 2 * s;
        return Truncate(new BigFloat(BinaryFloatFormat.IntegerSqrt(m), e / 2), precision);
    }

    /// <summary>The value times 2^f, truncated toward zero to an integer (a fixed-point number with f fraction bits).</summary>
    public BigInteger ToFixed(long f)
    {
        long shift = E + f;
        BigInteger magnitude = BigInteger.Abs(M);
        if (shift >= 0)
        {
            magnitude <<= (int)shift;
        }
        else if (-shift > magnitude.GetBitLength())
        {
            return BigInteger.Zero;
        }
        else
        {
            magnitude >>= (int)-shift;
        }

        return M.Sign < 0 ? -magnitude : magnitude;
    }

    /// <summary>An approximation good to about 60 bits, saturating to infinity or zero outside double's range.</summary>
    public double ToDouble()
    {
        if (M.IsZero)
        {
            return 0;
        }

        BigInteger magnitude = BigInteger.Abs(M);
        long shift = magnitude.GetBitLength() - 62;
        long top = (long)(shift > 0 ? magnitude >> (int)shift : magnitude << (int)-shift);
        long exponent = Math.Clamp(E + shift, -100_000, 100_000);
        double value = Math.ScaleB(top, (int)exponent);
        return M.Sign < 0 ? -value : value;
    }
}

/// <summary>
/// The arbitrary-precision kernels of <see cref="BinaryFloatMath"/>. Each kernel computes at a working precision of the
/// requested precision plus guard bits and returns a <see cref="BigFloat"/> whose relative error is below
/// <c>2^−precision</c>. The bound comes from counting truncation errors: every fixed-point truncation or integer
/// division is off by less than one unit of the working precision, a series of N terms adds under 2N units, and the
/// guard bits (at least 16 beyond what the count needs, and 64 at the public entry points) cover the count. This is a
/// hand analysis, not a machine-checked proof.
/// </summary>
internal static partial class BinaryFloatMath
{
    private const double Ln2Double = 0.69314718055994530942;

    private sealed class FixedConstant(Func<int, BigInteger> compute)
    {
        private readonly object _gate = new();
        private int _bits;
        private BigInteger _value;

        /// <summary>The constant with <paramref name="fractionBits"/> fraction bits, within 2 units of the last place.</summary>
        public BigInteger Get(int fractionBits)
        {
            lock (_gate)
            {
                if (fractionBits > _bits)
                {
                    int bits = Math.Max(fractionBits, _bits * 2);
                    _value = compute(bits);
                    _bits = bits;
                }

                return _value >> (_bits - fractionBits);
            }
        }
    }

    // π by Machin's formula, π/4 = 4·arctan(1/5) − arctan(1/239) (see e.g. J. M. Borwein and P. B. Borwein, "Pi and the AGM", Wiley 1987, ch. 11).
    private static readonly FixedConstant PiConstant = new(bits =>
    {
        int h = bits + 32;
        return ((16 * ArctanOfInverse(5, h)) - (4 * ArctanOfInverse(239, h))) >> 32;
    });

    // ln 2 = 2·artanh(1/3), since artanh(z) = ½·ln((1 + z)/(1 − z)).
    private static readonly FixedConstant Ln2Constant = new(bits =>
    {
        int h = bits + 32;
        return (2 * ArtanhOfInverse(3, h)) >> 32;
    });

    // ln 10 = 3·ln 2 + ln(5/4) = 6·artanh(1/3) + 2·artanh(1/9).
    private static readonly FixedConstant Ln10Constant = new(bits =>
    {
        int h = bits + 32;
        return ((6 * ArtanhOfInverse(3, h)) + (2 * ArtanhOfInverse(9, h))) >> 32;
    });

    /// <summary>arctan(1/n) · 2^bits by its Taylor series, each term truncated (error under one unit per term).</summary>
    private static BigInteger ArctanOfInverse(int n, int bits)
    {
        BigInteger power = (BigInteger.One << bits) / n;
        BigInteger sum = power;
        BigInteger n2 = (BigInteger)n * n;
        for (int k = 1; ; k++)
        {
            power /= n2;
            if (power.IsZero)
            {
                return sum;
            }

            BigInteger term = power / ((2 * k) + 1);
            sum = (k & 1) == 1 ? sum - term : sum + term;
        }
    }

    /// <summary>artanh(1/n) · 2^bits by its Taylor series.</summary>
    private static BigInteger ArtanhOfInverse(int n, int bits)
    {
        BigInteger power = (BigInteger.One << bits) / n;
        BigInteger sum = power;
        BigInteger n2 = (BigInteger)n * n;
        for (int k = 1; ; k++)
        {
            power /= n2;
            if (power.IsZero)
            {
                return sum;
            }

            sum += power / ((2 * k) + 1);
        }
    }

    internal static BigFloat PiValue(int precision) => new(PiConstant.Get(precision + 8), -(precision + 8));

    private static BigFloat Ln2Value(int precision) => new(Ln2Constant.Get(precision + 8), -(precision + 8));

    private static BigFloat Ln10Value(int precision) => new(Ln10Constant.Get(precision + 8), -(precision + 8));

    // ---- exp ------------------------------------------------------------------------------------------------------

    /// <summary>e^z for |z| ≤ 2^22, relative error below 2^−precision (plus z's own absolute error).</summary>
    private static BigFloat ExpCore(BigFloat z, int precision)
    {
        if (z.IsZero)
        {
            return BigFloat.One;
        }

        long k = (long)Math.Round(z.ToDouble() / Ln2Double);
        int kBits = (int)new BigInteger(Math.Abs(k)).GetBitLength();
        int f = precision + kBits + 16;
        BigInteger zf = z.ToFixed(f);
        BigInteger ln2 = Ln2Constant.Get(f + kBits + 4);
        BigInteger r = zf - ((k * ln2) >> (kBits + 4));
        return new BigFloat(ExpSmall(r, f), k - f);
    }

    /// <summary>e^r for |r| &lt; 1 in fixed point: Taylor series on r / 2^s, then s squarings.</summary>
    private static BigInteger ExpSmall(BigInteger r, int f)
    {
        int s = Math.Max(8, (int)Math.Sqrt(f) / 2);
        int h = f + s + 24 + (int)new BigInteger(f).GetBitLength();
        BigInteger x = r << (h - f - s);
        BigInteger one = BigInteger.One << h;
        BigInteger sum = one;
        BigInteger term = one;
        for (int k = 1; ; k++)
        {
            term = ((term * x) >> h) / k;
            if (term.IsZero)
            {
                break;
            }

            sum += term;
        }

        for (int i = 0; i < s; i++)
        {
            sum = (sum * sum) >> h;
        }

        return sum >> (h - f);
    }

    /// <summary>e^z − 1, relative error below 2^−precision.</summary>
    private static BigFloat ExpM1Core(BigFloat z, int precision)
    {
        if (z.IsZero)
        {
            return z;
        }

        long lz = z.LogB;
        if (lz < -precision - 2)
        {
            return z; // e^z − 1 = z(1 + z/2 + …), relative difference below 2^−precision.
        }

        if (lz < 0)
        {
            int f = precision + 16 + (int)Math.Max(0, -lz);
            BigInteger x = z.ToFixed(f);
            BigInteger term = x;
            BigInteger sum = x;
            for (int k = 2; ; k++)
            {
                term = ((term * x) >> f) / k;
                if (term.IsZero)
                {
                    break;
                }

                sum += term;
            }

            return new BigFloat(sum, -f);
        }

        // |z| ≥ 1: |e^z − 1| ≥ 1 − 1/e, so subtracting 1 loses at most two bits.
        return BigFloat.Sub(ExpCore(z, precision + 8), BigFloat.One, precision + 8);
    }

    // ---- log ------------------------------------------------------------------------------------------------------

    /// <summary>artanh(z) for |z| ≤ 1/2, by its series, relative error below 2^−precision.</summary>
    private static BigFloat ArtanhSeries(BigFloat z, int precision)
    {
        if (z.IsZero)
        {
            return z;
        }

        if (z.Sign < 0)
        {
            return ArtanhSeries(z.Negate(), precision).Negate(); // odd function; the series below needs z > 0
        }

        long lz = z.LogB;
        if (lz < -(precision / 2) - 2)
        {
            return z;
        }

        int f = precision + 16 + (int)Math.Max(0, -lz);
        BigInteger x = z.ToFixed(f);
        BigInteger x2 = (x * x) >> f;
        BigInteger power = x;
        BigInteger sum = x;
        for (int j = 1; ; j++)
        {
            power = (power * x2) >> f;
            if (power.IsZero)
            {
                break;
            }

            sum += power / ((2 * j) + 1);
        }

        return new BigFloat(sum, -f);
    }

    /// <summary>
    /// ln y for y &gt; 0. Relative error below 2^−precision when y is exact, or when |ln y| is not small compared with
    /// y's own relative error.
    /// </summary>
    private static BigFloat LogCore(BigFloat y, int precision)
    {
        int p = precision + 16;
        long k = y.LogB;
        BigFloat scaled = y.ScaleB(-k); // in [1, 2)
        if (scaled.ToDouble() > 1.4142135623730951)
        {
            k++;
            scaled = scaled.ScaleB(-1);
        }

        BigFloat num = BigFloat.Sub(scaled, BigFloat.One, p + 64);
        BigFloat den = BigFloat.Add(scaled, BigFloat.One, p + 64);
        BigFloat s = num.IsZero ? num : BigFloat.Div(num, den, p).ScaleB(0);
        BigFloat twoArtanh = ArtanhSeries(s, p).ScaleB(1);
        if (k == 0)
        {
            return twoArtanh;
        }

        int kBits = (int)new BigInteger(Math.Abs(k)).GetBitLength();
        BigFloat kLn2 = BigFloat.Mul(Ln2Value(p + kBits), BigFloat.FromInt(k), p + kBits);
        return BigFloat.Add(kLn2, twoArtanh, p);
    }

    /// <summary>ln(1 + t) for t &gt; −1, relative error below 2^−precision when t is exact or not near −1.</summary>
    private static BigFloat Log1PCore(BigFloat t, int precision)
    {
        if (t.IsZero)
        {
            return t;
        }

        int p = precision + 16;
        if (t.LogB <= -2)
        {
            // ln(1 + t) = 2·artanh(t / (2 + t)).
            BigFloat z = BigFloat.Div(t, BigFloat.Add(BigFloat.FromInt(2), t, p + 64), p);
            return ArtanhSeries(z, p).ScaleB(1);
        }

        return LogCore(BigFloat.Add(BigFloat.One, t, p + 64), precision);
    }

    // ---- trigonometric -----------------------------------------------------------------------------------------------

    /// <summary>sin r and cos r for |r| ≤ 0.8, each with relative error below 2^−precision.</summary>
    private static (BigFloat Sin, BigFloat Cos) SinCos(BigFloat r, int precision)
    {
        if (r.IsZero)
        {
            return (r, BigFloat.One);
        }

        long lr = r.LogB;
        if (lr < -(precision / 2) - 2)
        {
            return (r, BigFloat.One);
        }

        int f = precision + 16 + (int)Math.Max(0, -lr);
        BigInteger x = r.ToFixed(f);
        BigInteger x2 = (x * x) >> f;
        BigInteger sinTerm = x;
        BigInteger sin = x;
        BigInteger cosTerm = BigInteger.One << f;
        BigInteger cos = cosTerm;
        for (int k = 1; ; k++)
        {
            sinTerm = -((sinTerm * x2) >> f) / ((2 * k) * ((2 * k) + 1));
            cosTerm = -((cosTerm * x2) >> f) / (((2 * k) - 1) * (2 * k));
            if (sinTerm.IsZero && cosTerm.IsZero)
            {
                break;
            }

            sin += sinTerm;
            cos += cosTerm;
        }

        return (new BigFloat(sin, -f), new BigFloat(cos, -f));
    }

    /// <summary>
    /// Reduces an exact x to x = k·π/2 + r with |r| ≤ π/4 (slightly more), r with relative error below 2^−precision. The
    /// working precision grows until the cancellation in x − k·π/2 leaves enough bits (π is computed to as many bits as
    /// that needs).
    /// </summary>
    private static (int Quadrant, BigFloat R) ReduceHalfPi(BigFloat x, int precision)
    {
        if (Math.Abs(x.ToDouble()) < 0.78)
        {
            return (0, x);
        }

        long f = precision + 32 + Math.Max(0, x.LogB);
        while (true)
        {
            BigInteger halfPi = PiConstant.Get(checked((int)f)) >> 1; // within 2 units of π/2 · 2^f
            BigInteger xf = x.ToFixed(f);
            BigInteger k = BigInteger.DivRem((xf << 1) + halfPi, halfPi << 1, out BigInteger rem);
            if (rem.Sign < 0)
            {
                k -= 1;
            }

            BigInteger r = xf - (k * halfPi);
            BigInteger errorUnits = (2 * BigInteger.Abs(k)) + 4;
            long needed = errorUnits.GetBitLength() + precision + 8;
            long have = BigInteger.Abs(r).GetBitLength();
            if (!r.IsZero && have >= needed)
            {
                int quadrant = (int)(((k % 4) + 4) % 4);
                return (quadrant, BigFloat.Truncate(new BigFloat(r, -f), precision + 16));
            }

            f += needed - have + 32;
        }
    }

    /// <summary>arctan t, relative error below 2^−precision (plus t's own relative error, which arctan does not amplify).</summary>
    private static BigFloat AtanCore(BigFloat t, int precision)
    {
        if (t.IsZero)
        {
            return t;
        }

        int p = precision + 16;
        if (t.Sign < 0)
        {
            return AtanCore(t.Negate(), precision).Negate();
        }

        if (t.LogB >= 0 && t.ToDouble() > 1)
        {
            // arctan t = π/2 − arctan(1/t); the result is at least π/4.
            BigFloat inner = AtanCore(BigFloat.Div(BigFloat.One, t, p + 8), p);
            return BigFloat.Sub(PiValue(p + 8).ScaleB(-1), inner, p);
        }

        if (t.LogB < -(p / 2) - 2)
        {
            return t;
        }

        // arctan t = 2·arctan(t / (1 + √(1 + t²))), applied until t < 2^−8.
        int doublings = 0;
        while (t.LogB >= -8)
        {
            BigFloat root = BigFloat.Sqrt(BigFloat.Add(BigFloat.One, BigFloat.Mul(t, t, p + 16), p + 16), p + 16);
            t = BigFloat.Div(t, BigFloat.Add(BigFloat.One, root, p + 16), p + 16);
            doublings++;
        }

        int f = p + 16 + (int)Math.Max(0, -t.LogB);
        BigInteger x = t.ToFixed(f);
        BigInteger x2 = (x * x) >> f;
        BigInteger power = x;
        BigInteger sum = x;
        for (int k = 1; ; k++)
        {
            power = (power * x2) >> f;
            if (power.IsZero)
            {
                break;
            }

            BigInteger term = power / ((2 * k) + 1);
            sum = (k & 1) == 1 ? sum - term : sum + term;
        }

        return new BigFloat(sum, doublings - f);
    }
}
