namespace Crossdock.PostMerge;

/// <summary>Facts about the merged pull request, taken from the GitHub event.</summary>
public sealed record MergeContext(
    string Ticket,
    int PullRequestNumber,
    string PullRequestUrl,
    string MergeSha,
    string MergedBy,
    DateTimeOffset MergedAt,
    string RepoUrl)
{
    public string ShortSha => MergeSha[..Math.Min(7, MergeSha.Length)];

    public string WikiProgressLogUrl => $"{RepoUrl}/wiki/{ProgressLog.PageName}";

    public string ProofUrl => $"{RepoUrl}/blob/main/docs/proof/{Ticket}.md";
}
