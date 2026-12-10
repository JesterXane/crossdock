using System.Numerics;

namespace Crossdock.Infrastructure.Types;

/// <summary>
/// Exact conversions between <see cref="decimal"/> and the software binary formats. A <see cref="decimal"/> is a 96-bit
/// unsigned integer coefficient, a sign and a scale of 0 to 28 (<see href="https://learn.microsoft.com/en-us/dotnet/api/system.decimal"/>,
/// <see href="https://learn.microsoft.com/en-us/dotnet/api/system.decimal.getbits"/>).
/// </summary>
internal static class DecimalConversion
{
    private static readonly BigInteger CoefficientLimit = BigInteger.One << 96;

    /// <summary>The decimal's exact value, correctly rounded to <paramref name="format"/> (nearest, ties to even).</summary>
    public static BigInteger ToBinary(BinaryFloatFormat format, decimal value)
    {
        Span<int> parts = stackalloc int[4];
        decimal.GetBits(value, parts);
        BigInteger coefficient = ((BigInteger)(uint)parts[2] << 64) | ((BigInteger)(uint)parts[1] << 32) | (uint)parts[0];
        int scale = (parts[3] >> 16) & 0xFF;
        bool negative = parts[3] < 0;
        if (coefficient.IsZero)
        {
            return format.Zero(negative);
        }

        return format.RoundRational(negative, coefficient, BigInteger.Pow(10, scale), 0, MidpointRounding.ToEven);
    }

    /// <summary>
    /// The nearest decimal (ties to even) at the largest scale, 28 down to 0, whose rounded coefficient fits in 96 bits, with
    /// trailing fraction zeros removed. Throws <see cref="OverflowException"/> for NaN, infinities and values whose integer
    /// part needs more than 96 bits.
    /// </summary>
    public static decimal FromBinary(BinaryFloatFormat format, BigInteger bits)
    {
        FloatParts x = format.Unpack(bits);
        if (!x.IsFinite)
        {
            throw new OverflowException("Value was either too large or too small for a Decimal.");
        }

        if (x.IsZero)
        {
            return 0m;
        }

        for (int scale = 28; scale >= 0; scale--)
        {
            BigInteger scaled = x.Significand * BigInteger.Pow(10, scale);
            BigInteger coefficient = BinaryFloatFormat.ShiftRightRounded(scaled, -x.Exponent, x.Negative, false, MidpointRounding.ToEven);
            if (coefficient >= CoefficientLimit)
            {
                continue;
            }

            if (coefficient.IsZero)
            {
                return 0m;
            }

            while (scale > 0 && (coefficient % 10).IsZero)
            {
                coefficient /= 10;
                scale--;
            }

            return new decimal(
                (int)(uint)(coefficient & uint.MaxValue),
                (int)(uint)((coefficient >> 32) & uint.MaxValue),
                (int)(uint)(coefficient >> 64),
                x.Negative,
                (byte)scale);
        }

        throw new OverflowException("Value was either too large or too small for a Decimal.");
    }
}
