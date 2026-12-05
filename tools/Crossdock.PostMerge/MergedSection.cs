using System.Text;

namespace Crossdock.PostMerge;

/// <summary>The "## Merged" section of a Linear proof document. Upserting it twice gives the same result.</summary>
public static class MergedSection
{
    public const string Heading = "## Merged";

    public static string Render(MergeContext merge) =>
        new StringBuilder()
            .AppendLine(Heading)
            .AppendLine()
            .AppendLine("| | |")
            .AppendLine("| -- | -- |")
            .AppendLine($"| PR | {merge.PullRequestUrl} |")
            .AppendLine($"| Squash commit on `main` | `{merge.MergeSha}` |")
            .AppendLine($"| Merged by | {merge.MergedBy} |")
            .AppendLine($"| Merged at | {merge.MergedAt.UtcDateTime:yyyy-MM-dd HH:mm:ss} UTC |")
            .AppendLine($"| Wiki | {merge.WikiProgressLogUrl} |")
            .AppendLine()
            .AppendLine("Added by the post-merge workflow.")
            .ToString();

    /// <summary>Replaces an existing Merged section, or inserts one before the first other "## " heading (or at the end).</summary>
    public static string Upsert(string content, MergeContext merge)
    {
        var lines = content.ReplaceLineEndings("\n").TrimEnd('\n').Split('\n').ToList();
        var section = Render(merge).ReplaceLineEndings("\n").TrimEnd('\n').Split('\n');

        var start = lines.FindIndex(IsMergedHeading);
        if (start >= 0)
        {
            var end = lines.FindIndex(start + 1, IsH2);
            lines.RemoveRange(start, (end < 0 ? lines.Count : end) - start);
        }
        else
        {
            start = lines.FindIndex(IsH2);
            if (start < 0)
            {
                lines.Add("");
                start = lines.Count;
            }
        }

        lines.InsertRange(start, section.Append(""));
        return string.Join('\n', lines).TrimEnd('\n') + "\n";
    }

    private static bool IsH2(string line) => line.StartsWith("## ", StringComparison.Ordinal);

    private static bool IsMergedHeading(string line) => line.TrimEnd() == Heading;
}
