using System.Numerics;

namespace Crossdock.Infrastructure.Types;

/// <summary>
/// An exact decimal number: a signed 128-bit coefficient c and a scale s, with the value c × 10^−s.
/// It holds CrossDB's <c>DECIMAL(p, s)</c> values (wiki CrossDB-Storage-Format, "Values and types (DB 23)"):
/// |c| &lt; 10^38 and s from 0 to 38.
/// </summary>
/// <remarks>
/// <para>
/// Arithmetic is exact or throws; it never rounds silently. Addition, subtraction and remainder give the larger of
/// the two scales. Multiplication gives the sum of the scales; if that result does not fit (scale above 38 or 38
/// digits exceeded), trailing zero digits are dropped only as far as needed, and if it still does not fit the
/// operation throws <see cref="OverflowException"/>. Division (<see cref="op_Division"/>) is exact or throws; the
/// rounding forms are <see cref="Divide(ExactDecimal, ExactDecimal, int, MidpointRounding)"/> and
/// <see cref="Rescale(int, MidpointRounding)"/>, which take a <see cref="MidpointRounding"/> mode with the meanings
/// given in its documentation (https://learn.microsoft.com/en-us/dotnet/api/system.midpointrounding).
/// </para>
/// <para>
/// Equality, comparison and <see cref="GetHashCode"/> are numeric: 1.0 equals 1.00. The scale is kept for display
/// (<see cref="Scale"/>, <see cref="ToString()"/>).
/// </para>
/// <para>
/// Every operator is checked: the <c>checked</c> and unchecked forms behave the same and throw on overflow.
/// </para>
/// </remarks>
public readonly partial struct ExactDecimal
{
    /// <summary>The largest scale, and the largest number of digits in the coefficient: 38.</summary>
    public const int MaxScale = 38;

    /// <summary>The largest number of decimal digits in the coefficient: 38.</summary>
    public const int MaxPrecision = 38;

    // All static fields live in this file so their initialization order is defined (C# spec: static field
    // initializers run in textual order within one declaration, but the order across partial files is unspecified).
    private static readonly Int128[] Pow10Table = BuildPow10Table();
    private static readonly Int128 MaxCoefficient = Pow10Table[38] - 1;
    private static readonly BigInteger BigMaxCoefficient = MaxCoefficient;
    private static readonly UInt128 DecimalMaxMagnitude = ((UInt128)1 << 96) - 1;

    private readonly Int128 _coefficient;
    private readonly byte _scale;

    /// <summary>Creates the value <paramref name="coefficient"/> × 10^−<paramref name="scale"/>.</summary>
    /// <exception cref="ArgumentOutOfRangeException">|coefficient| ≥ 10^38, or scale is not 0 to 38.</exception>
    public ExactDecimal(Int128 coefficient, int scale)
    {
        ArgumentOutOfRangeException.ThrowIfNegative(scale);
        ArgumentOutOfRangeException.ThrowIfGreaterThan(scale, MaxScale);
        if (coefficient > MaxCoefficient || coefficient < -MaxCoefficient)
        {
            throw new ArgumentOutOfRangeException(nameof(coefficient), "The coefficient must be less than 10^38 in magnitude.");
        }

        _coefficient = coefficient;
        _scale = (byte)scale;
    }

    // Unvalidated: callers have checked the range.
    private ExactDecimal(Int128 coefficient, byte scale, bool _)
    {
        _coefficient = coefficient;
        _scale = scale;
    }

    /// <summary>The coefficient c in c × 10^−s.</summary>
    public Int128 Coefficient => _coefficient;

    /// <summary>The scale s in c × 10^−s: the number of digits after the decimal point in the canonical text.</summary>
    public int Scale => _scale;

    /// <summary>0, at scale 0.</summary>
    public static ExactDecimal Zero => default;

    /// <summary>1, at scale 0.</summary>
    public static ExactDecimal One => new(1, 0, true);

    /// <summary>−1, at scale 0.</summary>
    public static ExactDecimal NegativeOne => new(-1, 0, true);

    /// <summary>The largest value, 10^38 − 1, at scale 0.</summary>
    public static ExactDecimal MaxValue => new(MaxCoefficient, 0, true);

    /// <summary>The smallest value, −(10^38 − 1), at scale 0.</summary>
    public static ExactDecimal MinValue => new(-MaxCoefficient, 0, true);

    /// <summary>The same value with every trailing zero fraction digit removed (12.50 becomes 12.5; 0.00 becomes 0).</summary>
    public ExactDecimal Normalize()
    {
        Int128 c = _coefficient;
        int s = _scale;
        if (c == 0)
        {
            return Zero;
        }

        while (s > 0 && c % 10 == 0)
        {
            c /= 10;
            s--;
        }

        return new ExactDecimal(c, (byte)s, true);
    }

    /// <summary>
    /// The same value at scale <paramref name="scale"/>. Raising the scale is exact; lowering it rounds with
    /// <paramref name="mode"/>.
    /// </summary>
    /// <exception cref="ArgumentOutOfRangeException"><paramref name="scale"/> is not 0 to 38.</exception>
    /// <exception cref="ArgumentException"><paramref name="mode"/> is not a defined <see cref="MidpointRounding"/> value.</exception>
    /// <exception cref="OverflowException">The coefficient at the new scale would have more than 38 digits.</exception>
    public ExactDecimal Rescale(int scale, MidpointRounding mode)
    {
        ArgumentOutOfRangeException.ThrowIfNegative(scale);
        ArgumentOutOfRangeException.ThrowIfGreaterThan(scale, MaxScale);
        ValidateMode(mode);
        if (scale >= _scale)
        {
            if (!TryScaleUp(_coefficient, scale - _scale, out Int128 up))
            {
                throw new OverflowException($"The value has more than {MaxPrecision} digits at scale {scale}.");
            }

            return new ExactDecimal(up, (byte)scale, true);
        }

        BigInteger q = RoundDiv(_coefficient, Pow10Table[_scale - scale], mode);
        return FromBig(q, scale);
    }

    /// <summary>
    /// <paramref name="value"/> rounded to at most <paramref name="decimals"/> fraction digits with
    /// <paramref name="mode"/>, as <see cref="decimal.Round(decimal, int, MidpointRounding)"/> does: a value whose
    /// scale is already at most <paramref name="decimals"/> is returned unchanged.
    /// </summary>
    public static ExactDecimal Round(ExactDecimal value, int decimals, MidpointRounding mode)
    {
        ArgumentOutOfRangeException.ThrowIfNegative(decimals);
        ArgumentOutOfRangeException.ThrowIfGreaterThan(decimals, MaxScale);
        ValidateMode(mode);
        return value._scale <= decimals ? value : value.Rescale(decimals, mode);
    }

    /// <summary><paramref name="value"/> rounded to an integer (scale 0), halves to even.</summary>
    public static ExactDecimal Round(ExactDecimal value) => Round(value, 0, MidpointRounding.ToEven);

    /// <summary><paramref name="value"/> rounded to <paramref name="decimals"/> fraction digits, halves to even.</summary>
    public static ExactDecimal Round(ExactDecimal value, int decimals) => Round(value, decimals, MidpointRounding.ToEven);

    /// <summary>The integer part of <paramref name="value"/> (rounded toward zero), at scale 0.</summary>
    public static ExactDecimal Truncate(ExactDecimal value) => value.Rescale(0, MidpointRounding.ToZero);

    /// <summary>The largest integer not above <paramref name="value"/>, at scale 0.</summary>
    public static ExactDecimal Floor(ExactDecimal value) => value.Rescale(0, MidpointRounding.ToNegativeInfinity);

    /// <summary>The smallest integer not below <paramref name="value"/>, at scale 0.</summary>
    public static ExactDecimal Ceiling(ExactDecimal value) => value.Rescale(0, MidpointRounding.ToPositiveInfinity);

    /// <summary>
    /// <paramref name="dividend"/> / <paramref name="divisor"/>, rounded with <paramref name="mode"/> to exactly
    /// <paramref name="scale"/> fraction digits.
    /// </summary>
    /// <exception cref="DivideByZeroException"><paramref name="divisor"/> is zero.</exception>
    /// <exception cref="OverflowException">The rounded quotient has more than 38 digits at that scale.</exception>
    public static ExactDecimal Divide(ExactDecimal dividend, ExactDecimal divisor, int scale, MidpointRounding mode)
    {
        ArgumentOutOfRangeException.ThrowIfNegative(scale);
        ArgumentOutOfRangeException.ThrowIfGreaterThan(scale, MaxScale);
        ValidateMode(mode);
        if (divisor._coefficient == 0)
        {
            throw new DivideByZeroException();
        }

        // dividend / divisor = (ca × 10^sb) / (cb × 10^sa); the coefficient at scale s is that × 10^s.
        BigInteger num = (BigInteger)dividend._coefficient * BigInteger.Pow(10, divisor._scale + scale);
        BigInteger den = (BigInteger)divisor._coefficient * BigInteger.Pow(10, dividend._scale);
        return FromBig(RoundDiv(num, den, mode), scale);
    }

    /// <summary>
    /// The exact quotient, at the smallest scale that holds it exactly (1 / 8 is 0.125; 1.00 / 2 is 0.5).
    /// This is the <c>/</c> operator.
    /// </summary>
    /// <exception cref="DivideByZeroException"><paramref name="divisor"/> is zero.</exception>
    /// <exception cref="ArithmeticException">
    /// The quotient has no finite decimal expansion (1 / 3), or needs a scale above 38.
    /// </exception>
    /// <exception cref="OverflowException">The quotient has more than 38 digits.</exception>
    public static ExactDecimal DivideExact(ExactDecimal dividend, ExactDecimal divisor)
    {
        if (divisor._coefficient == 0)
        {
            throw new DivideByZeroException();
        }

        if (dividend._coefficient == 0)
        {
            return Zero;
        }

        BigInteger num = (BigInteger)dividend._coefficient * BigInteger.Pow(10, divisor._scale);
        BigInteger den = (BigInteger)divisor._coefficient * BigInteger.Pow(10, dividend._scale);
        if (den.Sign < 0)
        {
            num = -num;
            den = -den;
        }

        BigInteger g = BigInteger.GreatestCommonDivisor(num, den);
        num /= g;
        den /= g;

        // A reduced fraction has a finite decimal expansion exactly when its denominator is 2^a × 5^b,
        // and then the shortest expansion has max(a, b) fraction digits.
        int twos = 0;
        while (den.IsEven)
        {
            den >>= 1;
            twos++;
        }

        int fives = 0;
        while (den % 5 == 0)
        {
            den /= 5;
            fives++;
        }

        if (!den.IsOne)
        {
            throw new ArithmeticException("The quotient has no finite decimal expansion; use Divide with a scale and a rounding mode.");
        }

        int s = Math.Max(twos, fives);
        if (s > MaxScale)
        {
            throw new ArithmeticException($"The exact quotient needs {s} fraction digits; the most is {MaxScale}.");
        }

        BigInteger coefficient = num * BigInteger.Pow(2, s - twos) * BigInteger.Pow(5, s - fives);
        return FromBig(coefficient, s);
    }

    /// <summary>Compares two values numerically, ignoring scale: −1, 0 or 1.</summary>
    public static int Compare(ExactDecimal left, ExactDecimal right)
    {
        if (left._scale == right._scale)
        {
            return left._coefficient.CompareTo(right._coefficient);
        }

        return left._scale < right._scale
            ? CompareScaledUp(left._coefficient, right._scale - left._scale, right._coefficient)
            : -CompareScaledUp(right._coefficient, left._scale - right._scale, left._coefficient);
    }

    /// <inheritdoc/>
    public int CompareTo(ExactDecimal other) => Compare(this, other);

    /// <inheritdoc/>
    public int CompareTo(object? obj) => obj switch
    {
        null => 1,
        ExactDecimal other => Compare(this, other),
        _ => throw new ArgumentException($"Object must be of type {nameof(ExactDecimal)}.", nameof(obj)),
    };

    /// <summary>Numeric equality: 1.0 equals 1.00.</summary>
    public bool Equals(ExactDecimal other) => Compare(this, other) == 0;

    /// <inheritdoc/>
    public override bool Equals(object? obj) => obj is ExactDecimal other && Equals(other);

    /// <summary>A hash of the numeric value, so values that are <see cref="Equals(ExactDecimal)"/> hash the same.</summary>
    public override int GetHashCode()
    {
        ExactDecimal n = Normalize();
        return HashCode.Combine(n._coefficient, n._scale);
    }

    /// <summary>Numeric equality.</summary>
    public static bool operator ==(ExactDecimal left, ExactDecimal right) => Compare(left, right) == 0;

    /// <summary>Numeric inequality.</summary>
    public static bool operator !=(ExactDecimal left, ExactDecimal right) => Compare(left, right) != 0;

    /// <summary>Numeric order.</summary>
    public static bool operator <(ExactDecimal left, ExactDecimal right) => Compare(left, right) < 0;

    /// <summary>Numeric order.</summary>
    public static bool operator >(ExactDecimal left, ExactDecimal right) => Compare(left, right) > 0;

    /// <summary>Numeric order.</summary>
    public static bool operator <=(ExactDecimal left, ExactDecimal right) => Compare(left, right) <= 0;

    /// <summary>Numeric order.</summary>
    public static bool operator >=(ExactDecimal left, ExactDecimal right) => Compare(left, right) >= 0;

    /// <summary>The exact sum, at the larger of the two scales.</summary>
    /// <exception cref="OverflowException">The sum has more than 38 digits at that scale.</exception>
    public static ExactDecimal operator +(ExactDecimal left, ExactDecimal right) => AddCore(left, right._coefficient, right._scale);

    /// <summary>The exact difference, at the larger of the two scales.</summary>
    /// <exception cref="OverflowException">The difference has more than 38 digits at that scale.</exception>
    public static ExactDecimal operator -(ExactDecimal left, ExactDecimal right) => AddCore(left, -right._coefficient, right._scale);

    /// <summary>
    /// The exact product, at the sum of the scales; if that does not fit, trailing zero digits are dropped only as far
    /// as needed.
    /// </summary>
    /// <exception cref="OverflowException">The product does not fit in 38 digits at a scale of at most 38.</exception>
    public static ExactDecimal operator *(ExactDecimal left, ExactDecimal right)
    {
        BigInteger p = (BigInteger)left._coefficient * right._coefficient;
        int s = left._scale + right._scale;
        while ((s > MaxScale || BigInteger.Abs(p) > BigMaxCoefficient) && s > 0 && (p % 10).IsZero)
        {
            p /= 10;
            s--;
        }

        if (s > MaxScale)
        {
            throw new OverflowException($"The exact product needs a scale above {MaxScale}.");
        }

        return FromBig(p, s);
    }

    /// <summary>The exact quotient, or an exception: see <see cref="DivideExact"/>.</summary>
    public static ExactDecimal operator /(ExactDecimal left, ExactDecimal right) => DivideExact(left, right);

    /// <summary>
    /// The exact remainder of the division truncated toward zero, at the larger of the two scales; its sign is the
    /// dividend's, as <see cref="decimal"/>'s <c>%</c> (https://learn.microsoft.com/en-us/dotnet/csharp/language-reference/operators/arithmetic-operators#remainder-operator-).
    /// </summary>
    /// <exception cref="DivideByZeroException"><paramref name="right"/> is zero.</exception>
    public static ExactDecimal operator %(ExactDecimal left, ExactDecimal right)
    {
        if (right._coefficient == 0)
        {
            throw new DivideByZeroException();
        }

        int s = Math.Max(left._scale, right._scale);
        BigInteger a = (BigInteger)left._coefficient * BigInteger.Pow(10, s - left._scale);
        BigInteger b = (BigInteger)right._coefficient * BigInteger.Pow(10, s - right._scale);
        return FromBig(BigInteger.Remainder(a, b), s);
    }

    /// <summary>The negated value, at the same scale.</summary>
    public static ExactDecimal operator -(ExactDecimal value) => new(-value._coefficient, value._scale, true);

    /// <summary>The value itself.</summary>
    public static ExactDecimal operator +(ExactDecimal value) => value;

    /// <summary>The value plus 1, at the same scale.</summary>
    /// <exception cref="OverflowException">The result has more than 38 digits.</exception>
    public static ExactDecimal operator ++(ExactDecimal value) => AddCore(value, 1, 0);

    /// <summary>The value minus 1, at the same scale.</summary>
    /// <exception cref="OverflowException">The result has more than 38 digits.</exception>
    public static ExactDecimal operator --(ExactDecimal value) => AddCore(value, -1, 0);

    private static ExactDecimal AddCore(ExactDecimal left, Int128 rightCoefficient, int rightScale)
    {
        int s = Math.Max(left._scale, rightScale);
        if (TryScaleUp(left._coefficient, s - left._scale, out Int128 a) && TryScaleUp(rightCoefficient, s - rightScale, out Int128 b))
        {
            // |a|, |b| ≤ 10^38 − 1, so each test below is free of Int128 overflow.
            if ((b > 0 && a > MaxCoefficient - b) || (b < 0 && a < -MaxCoefficient - b))
            {
                throw new OverflowException($"The sum has more than {MaxPrecision} digits at scale {s}.");
            }

            return new ExactDecimal(a + b, (byte)s, true);
        }

        // An operand that overflows when aligned can still give a sum that fits (10^37 − 0.1), so work wider.
        BigInteger sum = (BigInteger)left._coefficient * BigInteger.Pow(10, s - left._scale)
            + (BigInteger)rightCoefficient * BigInteger.Pow(10, s - rightScale);
        return FromBig(sum, s);
    }

    // value × 10^k, if it stays within ±(10^38 − 1).
    private static bool TryScaleUp(Int128 value, int k, out Int128 result)
    {
        if (k == 0)
        {
            result = value;
            return true;
        }

        if (k > MaxScale)
        {
            result = 0;
            return value == 0;
        }

        Int128 limit = MaxCoefficient / Pow10Table[k];
        if (value > limit || value < -limit)
        {
            result = 0;
            return false;
        }

        result = value * Pow10Table[k];
        return true;
    }

    // Compares x × 10^k with y, where |x|, |y| ≤ 10^38 − 1 and k ≥ 1.
    private static int CompareScaledUp(Int128 x, int k, Int128 y)
    {
        if (TryScaleUp(x, k, out Int128 scaled))
        {
            return scaled.CompareTo(y);
        }

        // |x × 10^k| > 10^38 − 1 ≥ |y|, so x's sign decides.
        return x > 0 ? 1 : -1;
    }

    private static ExactDecimal FromBig(BigInteger coefficient, int scale)
    {
        if (scale < 0 || scale > MaxScale || BigInteger.Abs(coefficient) > BigMaxCoefficient)
        {
            throw new OverflowException($"The result has more than {MaxPrecision} digits at scale {scale}.");
        }

        return new ExactDecimal((Int128)coefficient, (byte)scale, true);
    }

    private static bool TryFromBig(BigInteger coefficient, int scale, out ExactDecimal result)
    {
        if (scale < 0 || scale > MaxScale || BigInteger.Abs(coefficient) > BigMaxCoefficient)
        {
            result = default;
            return false;
        }

        result = new ExactDecimal((Int128)coefficient, (byte)scale, true);
        return true;
    }

    // num / den rounded to an integer with mode (den ≠ 0).
    private static BigInteger RoundDiv(BigInteger num, BigInteger den, MidpointRounding mode)
    {
        if (den.Sign < 0)
        {
            num = -num;
            den = -den;
        }

        BigInteger q = BigInteger.DivRem(num, den, out BigInteger r);
        if (r.IsZero)
        {
            return q;
        }

        int sign = num.Sign;
        int half = (BigInteger.Abs(r) << 1).CompareTo(den);
        bool away = mode switch
        {
            MidpointRounding.ToEven => half > 0 || (half == 0 && !q.IsEven),
            MidpointRounding.AwayFromZero => half >= 0,
            MidpointRounding.ToZero => false,
            MidpointRounding.ToNegativeInfinity => sign < 0,
            MidpointRounding.ToPositiveInfinity => sign > 0,
            _ => throw new ArgumentException("Unknown rounding mode.", nameof(mode)),
        };
        return away ? q + sign : q;
    }

    private static void ValidateMode(MidpointRounding mode)
    {
        if ((uint)mode > (uint)MidpointRounding.ToPositiveInfinity)
        {
            throw new ArgumentException($"{mode} is not a defined {nameof(MidpointRounding)} value.", nameof(mode));
        }
    }

    private static Int128[] BuildPow10Table()
    {
        var table = new Int128[MaxScale + 1];
        table[0] = 1;
        for (int i = 1; i < table.Length; i++)
        {
            table[i] = table[i - 1] * 10;
        }

        return table;
    }
}
