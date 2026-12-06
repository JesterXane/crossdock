using System.Globalization;

namespace Crossdock.Messaging.Autoscaling;

/// <summary>
/// Formats a ratio as a percentage the same way on every platform ("30.0%").
/// The "P" format specifier depends on the ICU data in use: on Linux the invariant
/// culture writes "30.0 %" with a space, on Windows "30.0%".
/// </summary>
internal static class Percent
{
    public static string Format(double ratio, int decimals) =>
        (ratio * 100).ToString("F" + decimals.ToString(CultureInfo.InvariantCulture), CultureInfo.InvariantCulture) + "%";
}
