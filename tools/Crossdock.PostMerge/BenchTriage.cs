using System.Globalization;
using System.Text;
using Crossdock.BenchFormat;
using Crossdock.PostMerge.Linear;
using Crossdock.TermRecord.Charts;

namespace Crossdock.PostMerge;

/// <summary>A flagged benchmark of one run, as a ticket marker records it (DB 9 decision 38).</summary>
public sealed record BenchMarker(string Run, string Class, string Name)
{
    public const string Kind = "bench-triage";

    /// <summary>The marker as the last line of a comment: an inline code span in the result format's syntax.</summary>
    public string Line()
    {
        var record = Kind + " " + RecordSyntax.Format(("run", Run), ("class", Class), ("name", Name));
        if (record.Contains('`', StringComparison.Ordinal))
            throw new ArgumentException($"a backtick cannot appear in a marker: {record}");
        return $"`{record}`";
    }

    /// <summary>Every marker in a comment body: each line that is exactly one code span holding a bench-triage record.</summary>
    public static IEnumerable<BenchMarker> Find(string body)
    {
        foreach (var raw in body.Replace("\r\n", "\n", StringComparison.Ordinal).Split('\n'))
        {
            var line = raw.Trim();
            if (line.Length < 2 || line[0] != '`' || line[^1] != '`' || !line[1..].StartsWith(Kind + " ", StringComparison.Ordinal))
                continue;
            var v = RecordSyntax.Parse(line[(Kind.Length + 2)..^1], "run", "class", "name");
            yield return new BenchMarker(v[0], v[1], v[2]);
        }
    }
}

/// <summary>
/// The nightly's Linear side (DB 9, JAM-736, decisions 12, 12a, 12b and 37-42), in the store job's order (decision 40):
/// <see cref="RecordDecisionsAsync"/> before the push, <see cref="FileTicketsAsync"/> after it. Both are safe to repeat.
/// </summary>
public sealed class BenchTriage(IBenchLinear linear, TextWriter log, string repoUrl, string parent = BenchTriage.Parent)
{
    public const string Parent = "JAM-725";
    public const string Prefix = "DB perf: ";
    public const string AcceptedLabel = "Accepted regression";
    public const string ResultsBranch = "bench-results";
    public static readonly string[] Labels = ["Performance", "Tech debt"];

    public static string RegressionTitle(string bench, string cls) => $"{Prefix}regression in {bench} on {cls}";

    public static string GateTitle(GateRecord gate, string cls) =>
        string.Create(CultureInfo.InvariantCulture, $"{Prefix}random-read gate below {gate.Threshold * 100:0.##}% of fio on {cls}");

    /// <summary>Step 1: the decisions of closed regression tickets become accept records in each class's
    /// <c>accepts.txt</c> under <paramref name="results"/>. Done with the "Accepted regression" label accepts; Canceled
    /// means not a regression; plain Done (fixed in code) records nothing. Returns the number of records added.</summary>
    public async Task<int> RecordDecisionsAsync(string results, CancellationToken ct)
    {
        var added = 0;
        var tickets = await linear.ListChildrenAsync(parent, Prefix + "regression in ", ct);
        var byClass = new Dictionary<string, Accepts>();
        foreach (var ticket in tickets.Where(t => t.Closed).OrderBy(t => t.Identifier, StringComparer.Ordinal))
        {
            var decision = ticket.StateType switch
            {
                "completed" when ticket.Labels.Contains(AcceptedLabel) => Accepts.Accepted,
                "canceled" => Accepts.NotARegression,
                _ => null,
            };
            if (decision is null)
                continue;
            foreach (var marker in ticket.CommentBodies.SelectMany(BenchMarker.Find).Distinct())
            {
                var dir = Path.Combine(results, marker.Class);
                if (!Directory.Exists(dir))
                    throw new InvalidDataException($"{ticket.Identifier} names class {marker.Class}, which has no directory in {results}");
                if (!byClass.TryGetValue(marker.Class, out var accepts))
                    accepts = byClass[marker.Class] = ReadAccepts(dir);
                if (accepts.Entries.Any(a => a.Run == marker.Run && a.Name == marker.Name && a.Ticket == ticket.Identifier))
                    continue;
                byClass[marker.Class] = accepts.Append(new Accept(marker.Run, marker.Name, ticket.Identifier, decision));
                log.WriteLine($"{ticket.Identifier}: {decision} {marker.Name}, run {marker.Run} on {marker.Class}");
                added++;
            }
        }
        foreach (var (cls, accepts) in byClass)
            await File.WriteAllTextAsync(Path.Combine(results, cls, "accepts.txt"), accepts.Write(), new UTF8Encoding(false), ct);
        return added;
    }

    /// <summary>Step 3: one comment per flagged benchmark of each new run (a regression verdict or a failed gate), on
    /// the open ticket with its title, or a new one related to the closed tickets of that title. A run already marked
    /// on the ticket is skipped. <paramref name="results"/> is the pushed tree; <paramref name="newRuns"/> holds the
    /// night's run files as <c>&lt;class&gt;/&lt;id&gt;.txt</c>.</summary>
    public async Task<int> FileTicketsAsync(string results, string newRuns, CancellationToken ct)
    {
        var flags = new List<(string Title, BenchMarker Marker, Func<IReadOnlyList<RunFile>, string> Body, string Chart)>();
        foreach (var path in Directory.EnumerateFiles(newRuns, "*.txt", SearchOption.AllDirectories)
                     .Where(p => Path.GetFileName(p) != "accepts.txt").Order(StringComparer.Ordinal))
        {
            var run = ReadRun(path);
            var cls = run.Machine.Class;
            foreach (var v in run.Verdicts.Where(v => v.Result == "regression"))
                flags.Add((RegressionTitle(v.Name, cls), new BenchMarker(run.Run.Id, cls, v.Name), h => RegressionBody(run, v, h), v.Name));
            foreach (var g in run.Gates.Where(g => g.Result == "fail"))
                flags.Add((GateTitle(g, cls), new BenchMarker(run.Run.Id, cls, g.Name), h => GateBody(run, g, h), g.Name));
        }
        if (flags.Count == 0)
        {
            log.WriteLine("bench-triage: no flagged benchmark in the new runs.");
            return 0;
        }

        var tickets = (await linear.ListChildrenAsync(parent, Prefix, ct)).ToList();
        LinearParent? parentIssue = null;
        IReadOnlyList<string>? labelIds = null;
        var history = new Dictionary<string, (List<RunFile> Runs, Accepts Accepts)>();
        var commented = 0;
        foreach (var (title, marker, body, chartBench) in flags)
        {
            var open = tickets.FirstOrDefault(t => t.Title == title && !t.Closed);
            if (open is not null && open.CommentBodies.SelectMany(BenchMarker.Find).Contains(marker))
            {
                log.WriteLine($"{open.Identifier}: already lists run {marker.Run}");
                continue;
            }
            if (open is null)
            {
                parentIssue ??= await linear.GetParentAsync(parent, ct);
                labelIds ??= await linear.LabelIdsAsync(Labels, ct);
                open = await linear.CreateIssueAsync(parentIssue, title, Description(title), labelIds, ct);
                tickets.Add(open);
                log.WriteLine($"{open.Identifier}: opened \"{title}\"");
                foreach (var closed in tickets.Where(t => t.Title == title && t.Closed))
                    await linear.RelateAsync(open.Id, closed.Id, ct);
            }

            if (!history.TryGetValue(marker.Class, out var cls))
                cls = history[marker.Class] = BenchCharts.LoadClass(Path.Combine(results, marker.Class));
            var upTo = cls.Runs.TakeWhile(r => r.Run.Id != marker.Run).Append(cls.Runs.First(r => r.Run.Id == marker.Run)).ToList();
            var chart = BenchCharts.History(upTo, cls.Accepts, chartBench);
            await linear.UploadAttachmentAsync(open.Id, $"Chart: {chartBench}, run {marker.Run}", $"{marker.Run}.png", "image/png", chart.Png, ct);
            await linear.CreateCommentAsync(open.Id, body(upTo) + "\n\n" + marker.Line(), ct);
            tickets[tickets.FindIndex(t => t.Id == open.Id)] =
                open with { CommentBodies = [.. open.CommentBodies, marker.Line()] };
            log.WriteLine($"{open.Identifier}: added run {marker.Run}");
            commented++;
        }
        return commented;
    }

    private string RunLink(RunFile run) =>
        $"[{run.Run.Id}]({repoUrl}/blob/{ResultsBranch}/{Uri.EscapeDataString(run.Machine.Class)}/{Uri.EscapeDataString(run.Run.Id)}.txt)";

    /// <summary>The commits between the previous stored run of the class and this one.</summary>
    private string CommitRange(RunFile run, IReadOnlyList<RunFile> upTo)
    {
        var previous = upTo.Count > 1 ? upTo[^2] : null;
        return (previous?.Run.Commit, run.Run.Commit) switch
        {
            ({ } from, { } to) when from != to => $"[{Short(from)}...{Short(to)}]({repoUrl}/compare/{from}...{to})",
            (_, { } to) => $"[{Short(to)}]({repoUrl}/commit/{to}) (no earlier commit to compare)",
            _ => "unknown (the run records no commit)",
        };
    }

    private string RegressionBody(RunFile run, VerdictRecord v, IReadOnlyList<RunFile> upTo)
    {
        var b = run.Bench(v.Name);
        return string.Join('\n',
            $"**Regression** in `{v.Name}`, run {RunLink(run)}.",
            "",
            $"- Median: {Num(b?.MedianNs)} ns (99% interval {Num(b?.MedianLow)} to {Num(b?.MedianHigh)} ns)",
            $"- Baseline median: {Num(v.BaselineMedianNs)} ns over {v.BaselineRuns} runs",
            string.Create(CultureInfo.InvariantCulture, $"- Change: {Pct(v.Change)}, threshold {v.Threshold * 100:0.##}%, p = {Num(v.PValue)}"),
            $"- Commits: {CommitRange(run, upTo)}",
            "",
            $"Close as Done with the label \"{AcceptedLabel}\" to accept it, Canceled if it is not a regression, or plain Done once fixed in code.");
    }

    private string GateBody(RunFile run, GateRecord g, IReadOnlyList<RunFile> upTo) =>
        string.Join('\n',
            $"**Random-read gate failed**: `{g.Name}` against `{g.Limit}`, run {RunLink(run)}.",
            "",
            $"- Ratio to fio: {Num(g.Ratio)} (threshold {Num(g.Threshold)}), p = {Num(g.PValue)}",
            $"- Commits: {CommitRange(run, upTo)}");

    private static string Description(string title) =>
        $"""
        Opened by the CrossDB nightly benchmarks (DB 9, JAM-736): {title}.

        Each comment is one flagged run, with its numbers, the commit range and a chart. The comment's last line is a marker the triage reads back.

        For a regression: close as Done with the label "{AcceptedLabel}" to accept the slower numbers as the new baseline, Canceled if it is not a regression, or plain Done once it is fixed in code. A later flag after this ticket closes opens a new ticket.
        """;

    private static Accepts ReadAccepts(string dir)
    {
        var path = Path.Combine(dir, "accepts.txt");
        if (!File.Exists(path))
            return Accepts.Empty;
        try
        {
            return Accepts.Parse(File.ReadAllBytes(path));
        }
        catch (BenchFormatException e)
        {
            throw new InvalidDataException($"{path}: {e.Message}", e);
        }
    }

    private static RunFile ReadRun(string path)
    {
        try
        {
            return RunFile.Parse(File.ReadAllBytes(path));
        }
        catch (BenchFormatException e)
        {
            throw new InvalidDataException($"{path}: {e.Message}", e);
        }
    }

    private static string Short(string commit) => commit.Length > 12 ? commit[..12] : commit;

    private static string Num(double? v) => v?.ToString("G6", CultureInfo.InvariantCulture) ?? "none";

    private static string Pct(double? v) => v is { } x ? (x * 100).ToString("+0.0;-0.0;0.0", CultureInfo.InvariantCulture) + "%" : "none";
}
