using System.Text;
using Crossdock.PostMerge.Linear;

namespace Crossdock.PostMerge;

/// <summary>
/// The Linear side of the post-merge wrap-up. Every step is idempotent, so a failed run can be re-run.
/// The ticket moves to Done last, and only if every earlier step succeeded. <paramref name="repoFileExists"/> answers
/// whether a repo-relative path exists in the merged commit (see <see cref="ProofLinks"/>); without it, none does.
/// </summary>
public sealed class WrapUp(ILinearApi linear, TextWriter log, Func<string, bool>? repoFileExists = null)
{
    public const string DoneStateName = "Done";

    public static string DocumentTitle(string ticket) => $"Proof of done: {ticket}";

    public static string FileAttachmentTitle(string ticket) => $"Proof of done: {ticket}.md (file)";

    public static string CommentMarker(MergeContext merge) => $"Post-merge wrap-up for `{merge.ShortSha}`";

    /// <summary>Read-only preflight: the API key works, the issue exists and its team has a Done state.</summary>
    public async Task<(LinearIssue Issue, LinearState Done)> CheckAsync(string ticket, CancellationToken ct)
    {
        var issue = await linear.GetIssueAsync(ticket, ct);
        var done = issue.States.FirstOrDefault(s => s.Type == "completed" && s.Name == DoneStateName)
            ?? throw new InvalidOperationException($"Team of {ticket} has no completed state named '{DoneStateName}'.");

        log.WriteLine($"{ticket}: found in Linear; '{DoneStateName}' state available.");
        return (issue, done);
    }

    public async Task RunAsync(MergeContext merge, ProofDocument proof, CancellationToken ct)
    {
        var (issue, done) = await CheckAsync(merge.Ticket, ct);

        await FinalizeDocumentAsync(issue, merge, proof, ct);
        await ReuploadProofFileAsync(issue, merge, proof, ct);
        await CommentAsync(issue, merge, ct);

        await linear.SetStateAsync(issue.Id, done.Id, ct);
        log.WriteLine($"{merge.Ticket}: moved to {DoneStateName}.");
    }

    private async Task FinalizeDocumentAsync(LinearIssue issue, MergeContext merge, ProofDocument proof, CancellationToken ct)
    {
        var title = DocumentTitle(merge.Ticket);
        var existing = issue.Documents.FirstOrDefault(d => d.Title == title);

        // The proof's media links are relative to docs/proof/; in Linear they must be absolute or they return 404.
        string Prepare(string content) => MergedSection.Upsert(ProofLinks.Absolutize(content, merge, repoFileExists ?? (_ => false)), merge);

        if (existing is null)
        {
            await linear.CreateDocumentAsync(issue.Id, title, Prepare(proof.Body), ct);
            log.WriteLine($"{merge.Ticket}: created Linear document '{title}' with a Merged section.");
        }
        else
        {
            await linear.UpdateDocumentAsync(existing.Id, Prepare(existing.Content), ct);
            log.WriteLine($"{merge.Ticket}: updated the Merged section of '{title}'.");
        }
    }

    private async Task ReuploadProofFileAsync(LinearIssue issue, MergeContext merge, ProofDocument proof, CancellationToken ct)
    {
        // Upload first, then remove the earlier copies, so a failed upload never leaves the issue without the file.
        var title = FileAttachmentTitle(merge.Ticket);
        var previous = issue.Attachments.Where(a => a.Title == title).ToList();

        await linear.UploadAttachmentAsync(issue.Id, title, $"{merge.Ticket}.md", "text/markdown", Encoding.UTF8.GetBytes(proof.RawContent), ct);
        foreach (var old in previous)
            await linear.DeleteAttachmentAsync(old.Id, ct);

        log.WriteLine($"{merge.Ticket}: re-uploaded {merge.Ticket}.md from main.");
    }

    private async Task CommentAsync(LinearIssue issue, MergeContext merge, CancellationToken ct)
    {
        var marker = CommentMarker(merge);
        if (issue.CommentBodies.Any(b => b.Contains(marker, StringComparison.Ordinal)))
        {
            log.WriteLine($"{merge.Ticket}: wrap-up comment already posted.");
            return;
        }

        var body = new StringBuilder()
            .AppendLine($"{marker} ([PR #{merge.PullRequestNumber}]({merge.PullRequestUrl}), merged by {merge.MergedBy}).")
            .AppendLine()
            .AppendLine($"- Wiki published; Progress Log updated: {merge.WikiProgressLogUrl}")
            .AppendLine($"- Linear document \"{DocumentTitle(merge.Ticket)}\": Merged section added")
            .AppendLine($"- Proof file re-uploaded from `main`: {merge.ProofUrl}")
            .AppendLine($"- Status: moved to {DoneStateName}")
            .ToString();

        await linear.CreateCommentAsync(issue.Id, body, ct);
        log.WriteLine($"{merge.Ticket}: posted wrap-up comment.");
    }
}
