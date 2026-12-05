namespace Crossdock.PostMerge.Tests;

public class ProgressLogTests
{
    private const string Repo = "https://github.com/JesterXane/crossdock";
    private const string Linear = "https://linear.app/jgodowns/issue";

    private static ProofDocument Proof(string ticket, string title = "Title", string summary = "Summary") =>
        new(ticket, title, summary, "", "");

    private static CommitInfo Commit(string subject, string date, string sha = "abcdef1234567890") =>
        new(sha, sha[..7], DateTimeOffset.Parse(date), subject);

    [Fact]
    public void Rows_are_newest_first_with_commit_and_PR_links()
    {
        var history = new[]
        {
            Commit("JAM-45: Require PRs for main (#1)", "2026-12-05T18:37:14Z", "6beecb4a05ffe5d2"),
            Commit("Add proof-of-done docs", "2026-12-05T18:20:00Z"),
            Commit("JAM-6: Create .NET 10 solution", "2026-12-05T17:47:09Z", "183d27ca522e9028"),
        };

        var page = ProgressLog.Render([Proof("JAM-6"), Proof("JAM-45")], history, Repo, Linear);
        var rows = page.Split('\n').Where(l => l.StartsWith("| 2026")).ToList();

        Assert.Equal(2, rows.Count);
        Assert.Contains("[JAM-45]", rows[0]);
        Assert.Contains($"[`6beecb4`]({Repo}/commit/6beecb4a05ffe5d2) ([#1]({Repo}/pull/1))", rows[0]);
        Assert.Contains("[JAM-6]", rows[1]);
        Assert.Contains($"[docs/proof/JAM-6.md]({Repo}/blob/main/docs/proof/JAM-6.md)", rows[1]);
    }

    [Fact]
    public void Ticket_without_a_commit_on_main_is_listed_with_dashes()
    {
        var page = ProgressLog.Render([Proof("JAM-9")], [], Repo, Linear);

        Assert.Contains("| — | [JAM-9]", page);
    }

    [Fact]
    public void Pipes_in_text_are_escaped()
    {
        var page = ProgressLog.Render([Proof("JAM-1", summary: "a | b")], [], Repo, Linear);

        Assert.Contains(@"a \| b", page);
    }

    [Fact]
    public void FindTicketCommit_does_not_match_a_longer_key()
    {
        var history = new[] { Commit("JAM-45: something", "2026-12-05T00:00:00Z") };

        Assert.Null(ProgressLog.FindTicketCommit("JAM-4", history));
    }

    [Fact]
    public void Render_is_deterministic() =>
        Assert.Equal(
            ProgressLog.Render([Proof("JAM-1"), Proof("JAM-2")], [], Repo, Linear),
            ProgressLog.Render([Proof("JAM-2"), Proof("JAM-1")], [], Repo, Linear));
}
