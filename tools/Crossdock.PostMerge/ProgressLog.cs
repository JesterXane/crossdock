using System.Text;
using System.Text.RegularExpressions;

namespace Crossdock.PostMerge;

/// <summary>Builds the wiki Progress Log from the proof documents and their commits on main.</summary>
public static partial class ProgressLog
{
    public const string PageName = "Progress-Log";

    [GeneratedRegex(@"\(#(?<pr>\d+)\)\s*$")]
    private static partial Regex PullRequestSuffix();

    public static string Render(IEnumerable<ProofDocument> proofs, IReadOnlyList<CommitInfo> mainHistory, string repoUrl, string linearIssueBaseUrl)
    {
        var rows = proofs
            .Select(p => (Proof: p, Commit: FindTicketCommit(p.Ticket, mainHistory)))
            .OrderByDescending(r => r.Commit?.Date ?? DateTimeOffset.MinValue)
            .ThenByDescending(r => TicketKey.Number(r.Proof.Ticket));

        var page = new StringBuilder()
            .AppendLine("# Progress Log")
            .AppendLine()
            .AppendLine("One entry per finished ticket, newest first. Each links to its proof-of-done document.")
            .AppendLine()
            .AppendLine("_Generated from `docs/proof/` on every merge to `main`. Edits made on GitHub are overwritten._")
            .AppendLine()
            .AppendLine("| Date | Ticket | Summary | Commit | Proof of done |")
            .AppendLine("| -- | -- | -- | -- | -- |");

        foreach (var (proof, commit) in rows)
        {
            var date = commit?.Date.UtcDateTime.ToString("yyyy-MM-dd") ?? "—";
            var commitCell = commit is null ? "—" : CommitCell(commit, repoUrl);
            page.AppendLine(
                $"| {date} | [{proof.Ticket}]({linearIssueBaseUrl}/{proof.Ticket}) {Escape(proof.Title)} | {Escape(proof.Summary)} | {commitCell} " +
                $"| [docs/proof/{proof.Ticket}.md]({repoUrl}/blob/main/docs/proof/{proof.Ticket}.md) |");
        }

        return page.ToString();
    }

    /// <summary>The newest commit on main whose subject starts with "JAM-N:". With squash merges this is the PR's commit.</summary>
    public static CommitInfo? FindTicketCommit(string ticket, IReadOnlyList<CommitInfo> mainHistory) =>
        mainHistory.FirstOrDefault(c => c.Subject.StartsWith($"{ticket}:", StringComparison.Ordinal));

    private static string CommitCell(CommitInfo commit, string repoUrl)
    {
        var cell = $"[`{commit.ShortSha}`]({repoUrl}/commit/{commit.Sha})";
        var pr = PullRequestSuffix().Match(commit.Subject);
        return pr.Success ? $"{cell} ([#{pr.Groups["pr"].Value}]({repoUrl}/pull/{pr.Groups["pr"].Value}))" : cell;
    }

    private static string Escape(string text) => text.Replace("|", "\\|");
}
