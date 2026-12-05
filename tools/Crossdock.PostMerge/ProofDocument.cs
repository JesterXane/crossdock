namespace Crossdock.PostMerge;

/// <summary>A docs/proof/JAM-N.md file: front matter (ticket, title, summary) and a Markdown body.</summary>
public sealed record ProofDocument(string Ticket, string Title, string Summary, string Body, string RawContent)
{
    private const string Fence = "---";

    public static ProofDocument Parse(string content)
    {
        var lines = content.ReplaceLineEndings("\n").Split('\n');
        if (lines.Length == 0 || lines[0].Trim() != Fence)
            throw new FormatException("Proof document has no front matter.");

        var end = Array.FindIndex(lines, 1, l => l.Trim() == Fence);
        if (end < 0)
            throw new FormatException("Proof document front matter is not closed.");

        var fields = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase);
        foreach (var line in lines[1..end])
        {
            var colon = line.IndexOf(':');
            if (colon > 0)
                fields[line[..colon].Trim()] = line[(colon + 1)..].Trim();
        }

        string Required(string name) =>
            fields.TryGetValue(name, out var value) && value.Length > 0
                ? value
                : throw new FormatException($"Proof document front matter is missing '{name}'.");

        var body = string.Join('\n', lines[(end + 1)..]).TrimStart('\n');
        return new ProofDocument(Required("ticket"), Required("title"), Required("summary"), body, content);
    }

    public static IReadOnlyList<ProofDocument> LoadAll(string proofDirectory) =>
        Directory.Exists(proofDirectory)
            ? Directory.GetFiles(proofDirectory, "*.md").Select(f => Parse(File.ReadAllText(f))).ToList()
            : [];

    public static string PathFor(string repoRoot, string ticket) => Path.Combine(repoRoot, "docs", "proof", $"{ticket}.md");
}
