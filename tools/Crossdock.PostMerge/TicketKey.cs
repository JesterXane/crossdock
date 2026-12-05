using System.Text.RegularExpressions;

namespace Crossdock.PostMerge;

public static partial class TicketKey
{
    // Linear branch names look like "jamesgodowns21/jam-46-automate-..."; PR titles start with "JAM-46:".
    [GeneratedRegex(@"(?:^|/)(?<team>[a-z]+)-(?<number>\d+)(?:-|$)", RegexOptions.IgnoreCase)]
    private static partial Regex BranchPattern();

    [GeneratedRegex(@"^(?<team>[A-Z]+)-(?<number>\d+):")]
    private static partial Regex TitlePattern();

    public static string? FromBranch(string branch) => Format(BranchPattern().Match(branch));

    public static string? FromTitle(string title) => Format(TitlePattern().Match(title));

    public static string? Resolve(string branch, string title) => FromBranch(branch) ?? FromTitle(title);

    public static int Number(string key) => int.Parse(key[(key.IndexOf('-') + 1)..]);

    private static string? Format(Match match) =>
        match.Success ? $"{match.Groups["team"].Value.ToUpperInvariant()}-{match.Groups["number"].Value}" : null;
}
