using Crossdock.Contracts;

namespace Crossdock.Pim.Domain;

/// <summary>
/// GS1 Global Trade Item Numbers. GTIN-8, -12, -13 and -14 are accepted and stored as 14 digits, left-padded with zeros.
/// The last digit is a mod-10 check digit: from the right, excluding the check digit, weights alternate 3, 1, 3, 1…
/// </summary>
internal static class Gtin
{
    public const int Length = 14;

    private static readonly int[] AcceptedLengths = [8, 12, 13, 14];

    /// <summary>Validates a GTIN and returns it as 14 digits, or a message saying what is wrong.</summary>
    public static Result<string, string> Normalize(string? value)
    {
        if (string.IsNullOrEmpty(value))
            return Result<string, string>.Failure("A GTIN is required.");
        if (!value.All(char.IsAsciiDigit))
            return Result<string, string>.Failure($"GTIN '{value}' must contain digits only.");
        if (!AcceptedLengths.Contains(value.Length))
            return Result<string, string>.Failure($"GTIN '{value}' has {value.Length} digits; a GTIN has 8, 12, 13 or 14.");

        var expected = CheckDigit(value[..^1]);
        if (value[^1] - '0' != expected)
            return Result<string, string>.Failure($"GTIN '{value}' has check digit {value[^1]}; expected {expected}.");

        return Result<string, string>.Success(value.PadLeft(Length, '0'));
    }

    /// <summary>The GS1 mod-10 check digit for the digits that precede it.</summary>
    public static int CheckDigit(string digitsWithoutCheck)
    {
        var sum = 0;
        for (var i = 0; i < digitsWithoutCheck.Length; i++)
        {
            var digit = digitsWithoutCheck[^(i + 1)] - '0';
            sum += i % 2 == 0 ? digit * 3 : digit;
        }

        return (10 - sum % 10) % 10;
    }

    /// <summary>Appends the check digit to 7, 11, 12 or 13 digits.</summary>
    public static string WithCheckDigit(string digitsWithoutCheck) => digitsWithoutCheck + CheckDigit(digitsWithoutCheck);

    /// <summary>
    /// A packaging-level GTIN-14: indicator digit (1–8) + the first 12 digits of the base item's GTIN-13 + a new check digit.
    /// </summary>
    public static string ForPackagingLevel(int indicator, string baseGtin13)
    {
        if (indicator is < 1 or > 8)
            throw new ArgumentOutOfRangeException(nameof(indicator), indicator, "A packaging indicator is 1 to 8.");
        if (baseGtin13.Length != 13)
            throw new ArgumentException("The base GTIN must have 13 digits.", nameof(baseGtin13));
        return WithCheckDigit(indicator + baseGtin13[..12]);
    }
}
