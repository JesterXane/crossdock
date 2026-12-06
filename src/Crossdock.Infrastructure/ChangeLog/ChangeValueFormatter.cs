using System.Globalization;

namespace Crossdock.Infrastructure.ChangeLog;

/// <summary>Formats column values as invariant-culture text for the change log.</summary>
public static class ChangeValueFormatter
{
    public static string? Format(object? value) => value switch
    {
        null => null,
        string s => s,
        Guid g => g.ToString("D"),
        DateTime d => d.ToString("O", CultureInfo.InvariantCulture),
        DateTimeOffset o => o.ToString("O", CultureInfo.InvariantCulture),
        bool b => b ? "true" : "false",
        Enum e => e.ToString(),
        IFormattable f => f.ToString(null, CultureInfo.InvariantCulture),
        _ => value.ToString(),
    };
}
