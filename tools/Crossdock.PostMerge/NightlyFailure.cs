using System.Text.Json.Nodes;
using Crossdock.PostMerge.Linear;

namespace Crossdock.PostMerge;

/// <summary>A failed job of a workflow run, with the steps that failed.</summary>
public sealed record FailedJob(string Name, string Url, IReadOnlyList<string> FailedSteps);

/// <summary>
/// A scheduled nightly's failure, filed in Linear so it is looked at the next day (DB 9, JAM-736; the user's decision of
/// 2026-12-09). One open ticket per workflow, "DB nightly failed: &lt;workflow&gt;", among JAM-725's children: a failed
/// run adds a comment with its link and failed jobs, and opens a new ticket (related to the closed ones) when none is
/// open. Failures that already have their own ticket (a benchmark regression or a failed gate, the bench legs'
/// "Verdict" step) are passed as <c>ignoredSteps</c> and skipped. Safe to repeat: a run already listed is skipped.
/// </summary>
public sealed class NightlyFailure(IBenchLinear linear, TextWriter log, string parent = BenchTriage.Parent)
{
    public const string Prefix = "DB nightly failed: ";

    public static string Title(string workflow) => Prefix + workflow;

    /// <summary>The failed jobs in <c>gh run view --json jobs</c> output, minus those whose only failed steps are
    /// in <paramref name="ignoredSteps"/>.</summary>
    public static List<FailedJob> FailedJobs(string jobsJson, IReadOnlyCollection<string> ignoredSteps)
    {
        var jobs = JsonNode.Parse(jobsJson)?["jobs"] as JsonArray
            ?? throw new InvalidDataException("expected gh run view --json jobs output, with a jobs array");
        var failed = new List<FailedJob>();
        foreach (var job in jobs.OfType<JsonObject>())
        {
            if (job["conclusion"]?.GetValue<string>() != "failure")
                continue;
            var steps = (job["steps"] as JsonArray ?? [])
                .OfType<JsonObject>()
                .Where(s => s["conclusion"]?.GetValue<string>() == "failure")
                .Select(s => s["name"]?.GetValue<string>() ?? "?")
                .ToList();
            if (steps.Count > 0 && steps.All(ignoredSteps.Contains))
                continue;
            failed.Add(new FailedJob(job["name"]?.GetValue<string>() ?? "?", job["url"]?.GetValue<string>() ?? "", steps));
        }
        return failed;
    }

    /// <summary>Files the failure; returns false when nothing needed filing (no failed job left, or the run is
    /// already on the open ticket).</summary>
    public async Task<bool> FileAsync(string workflow, string runUrl, IReadOnlyList<FailedJob> failed, CancellationToken ct)
    {
        if (failed.Count == 0)
        {
            log.WriteLine("nightly-failure: no failure to file (only failures with their own tickets, or none).");
            return false;
        }
        var title = Title(workflow);
        var tickets = await linear.ListChildrenAsync(parent, title, ct);
        var open = tickets.FirstOrDefault(t => t.Title == title && !t.Closed);
        if (open is not null && open.CommentBodies.Any(b => b.Contains(runUrl, StringComparison.Ordinal)))
        {
            log.WriteLine($"{open.Identifier}: already lists {runUrl}");
            return false;
        }
        if (open is null)
        {
            var parentIssue = await linear.GetParentAsync(parent, ct);
            var labels = await linear.LabelIdsAsync(["Bug"], ct);
            open = await linear.CreateIssueAsync(parentIssue, title,
                $"""
                The scheduled run of the workflow "{workflow}" failed. Each comment is one failed night, with the run and its failed jobs.

                Look at the failure, fix the cause on a branch of this ticket, and close the ticket. A later failure while it is open adds a comment; a failure after it closes opens a new ticket.
                """,
                labels, ct);
            log.WriteLine($"{open.Identifier}: opened \"{title}\"");
            foreach (var closed in tickets.Where(t => t.Title == title && t.Closed))
                await linear.RelateAsync(open.Id, closed.Id, ct);
        }
        var lines = failed.Select(j =>
            $"- [{j.Name}]({j.Url}): {(j.FailedSteps.Count == 0 ? "no failed step recorded" : string.Join(", ", j.FailedSteps.Select(s => $"\"{s}\"")))}");
        await linear.CreateCommentAsync(open.Id, $"**Failed run:** {runUrl}\n\n{string.Join('\n', lines)}", ct);
        log.WriteLine($"{open.Identifier}: added {runUrl}");
        return true;
    }
}
