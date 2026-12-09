using System.Text;
using Crossdock.BenchFormat;
using Crossdock.PostMerge.Linear;

namespace Crossdock.PostMerge.Tests;

/// <summary>bench-triage (DB 9, decisions 12, 12b, 38-40) against a fake Linear, on run files made from the Rust
/// writer's golden file.</summary>
public sealed class BenchTriageTests : IDisposable
{
    private const string Class = "linux-x86_64-4c8t-16g-0a1b2c3d";
    private const string Repo = "https://github.com/o/r";
    private readonly string root = Path.Combine(Path.GetTempPath(), $"bench-triage-{Guid.NewGuid():N}");
    private string Results => Path.Combine(root, "results");
    private string New => Path.Combine(root, "new");

    public void Dispose()
    {
        if (Directory.Exists(root))
            Directory.Delete(root, recursive: true);
    }

    private static string Id(int n) => $"2026-12-{n:00}T03-17-00Z-0123456789ab";

    /// <summary>The golden run as night <paramref name="n"/>, with demo/a's verdict and the gate's result.</summary>
    private static string Run(int n, string verdict, string gate)
    {
        var golden = Encoding.UTF8.GetString(File.ReadAllBytes(Path.Combine(RepoRoot.Find(),
            "crossdb", "testing", "crossdb-bench-format", "golden", "bench-result", "v1", "full.txt")));
        return golden
            .Replace("id=2026-12-09T03-17-00Z-0123456789ab", $"id={Id(n)}", StringComparison.Ordinal)
            .Replace("commit=0123456789abcdef0123456789abcdef01234567", $"commit={n:x2}23456789abcdef0123456789abcdef01234567", StringComparison.Ordinal)
            .Replace("unix_s=1796786220", $"unix_s={1796786220 + n * 86400}", StringComparison.Ordinal)
            .Replace("verdict name=demo/a result=pass", $"verdict name=demo/a result={verdict}", StringComparison.Ordinal)
            .Replace("result=fail\n", $"result={gate}\n", StringComparison.Ordinal);
    }

    /// <summary>Stores nights in the results tree; the last one is also the new run.</summary>
    private void Nights(params (int N, string Verdict, string Gate)[] nights)
    {
        Directory.CreateDirectory(Path.Combine(Results, Class));
        Directory.CreateDirectory(Path.Combine(New, Class));
        foreach (var (n, v, g) in nights)
            File.WriteAllText(Path.Combine(Results, Class, Id(n) + ".txt"), Run(n, v, g));
        var last = nights[^1];
        File.WriteAllText(Path.Combine(New, Class, Id(last.N) + ".txt"), Run(last.N, last.Verdict, last.Gate));
    }

    private static string Regression => BenchTriage.RegressionTitle("demo/a", Class);

    [Fact]
    public void A_marker_round_trips_through_a_comment_and_quotes_names_with_spaces()
    {
        var marker = new BenchMarker(Id(1), Class, "demo/b c");
        Assert.Equal($"`bench-triage run={Id(1)} class={Class} name=\"demo/b c\"`", marker.Line());
        Assert.Equal([marker], BenchMarker.Find($"**Regression**\r\n\r\n- numbers\n\n{marker.Line()}").ToList());
        Assert.Empty(BenchMarker.Find("`other record`\nbench-triage run=x class=y name=z"));
        Assert.Throws<BenchFormatException>(() => BenchMarker.Find("`bench-triage run=x`").ToList());
        Assert.Throws<ArgumentException>(() => new BenchMarker("a`b", Class, "n").Line());
    }

    [Fact]
    public void The_gate_title_carries_its_threshold()
    {
        var gate = new GateRecord("g", "l", 0.7, 0.8, 0.001, "fail");
        Assert.Equal($"DB perf: random-read gate below 80% of fio on {Class}", BenchTriage.GateTitle(gate, Class));
    }

    [Fact]
    public async Task A_new_regression_and_gate_failure_open_two_tickets_with_a_comment_and_chart_each()
    {
        Nights((1, "no-baseline", "pass"), (2, "regression", "fail"));
        var linear = new FakeLinear();

        var n = await new BenchTriage(linear, TextWriter.Null, Repo).FileTicketsAsync(Results, New, CancellationToken.None);

        Assert.Equal(2, n);
        Assert.Equal([Regression, $"DB perf: random-read gate below 80% of fio on {Class}"], linear.Tickets.Select(t => t.Title));
        Assert.All(linear.Tickets, t => Assert.Single(t.CommentBodies));
        var comment = linear.Tickets[0].CommentBodies[0];
        Assert.Contains($"[{Id(2)}]({Repo}/blob/bench-results/{Class}/{Id(2)}.txt)", comment);
        Assert.Contains($"[0123456789ab...0223456789ab]({Repo}/compare/0123456789abcdef0123456789abcdef01234567...0223456789abcdef0123456789abcdef01234567)", comment);
        Assert.Contains("threshold 5%", comment);
        Assert.EndsWith(new BenchMarker(Id(2), Class, "demo/a").Line(), comment);
        Assert.Equal(2, linear.Uploads.Count);
        Assert.Equal(["Performance", "Tech debt"], linear.CreatedLabels);
        Assert.Empty(linear.Relations);
    }

    [Fact]
    public async Task Running_twice_adds_nothing_and_a_later_flag_comments_on_the_open_ticket()
    {
        Nights((1, "no-baseline", "pass"), (2, "regression", "pass"));
        var linear = new FakeLinear();
        var triage = new BenchTriage(linear, TextWriter.Null, Repo);
        await triage.FileTicketsAsync(Results, New, CancellationToken.None);

        Assert.Equal(0, await triage.FileTicketsAsync(Results, New, CancellationToken.None));

        Directory.Delete(New, recursive: true);
        Nights((3, "regression", "pass"));
        Assert.Equal(1, await triage.FileTicketsAsync(Results, New, CancellationToken.None));
        Assert.Single(linear.Tickets);
        Assert.Equal(2, linear.Tickets[0].CommentBodies.Count);
    }

    [Fact]
    public async Task A_flag_after_the_ticket_closed_opens_a_new_ticket_related_to_the_old_one()
    {
        Nights((1, "no-baseline", "pass"), (2, "regression", "pass"));
        var linear = new FakeLinear();
        linear.Add("JAM-900", Regression, "completed", [], [new BenchMarker(Id(1), Class, "demo/a").Line()]);

        await new BenchTriage(linear, TextWriter.Null, Repo).FileTicketsAsync(Results, New, CancellationToken.None);

        Assert.Equal(2, linear.Tickets.Count);
        Assert.Equal([("JAM-1000", "JAM-900")], linear.Relations);
    }

    [Fact]
    public async Task No_flag_means_no_Linear_call()
    {
        Nights((1, "pass", "pass"));
        var linear = new FakeLinear();
        Assert.Equal(0, await new BenchTriage(linear, TextWriter.Null, Repo).FileTicketsAsync(Results, New, CancellationToken.None));
        Assert.Equal(0, linear.Reads);
    }

    [Fact]
    public async Task Closed_tickets_become_accept_records_once()
    {
        Nights((1, "regression", "pass"), (2, "regression", "pass"), (3, "regression", "pass"));
        string M(int n) => "numbers\n\n" + new BenchMarker(Id(n), Class, "demo/a").Line();
        var linear = new FakeLinear();
        linear.Add("JAM-901", Regression, "completed", [BenchTriage.AcceptedLabel, "Performance"], [M(1), M(2)]);
        linear.Add("JAM-902", Regression, "canceled", [], [M(3)]);
        linear.Add("JAM-903", Regression, "completed", [], [M(3)]); // fixed in code: nothing
        linear.Add("JAM-904", Regression, "started", [BenchTriage.AcceptedLabel], [M(3)]); // still open: nothing
        var triage = new BenchTriage(linear, TextWriter.Null, Repo);

        Assert.Equal(3, await triage.RecordDecisionsAsync(Results, CancellationToken.None));
        Assert.Equal(0, await triage.RecordDecisionsAsync(Results, CancellationToken.None));

        var accepts = Accepts.Parse(File.ReadAllText(Path.Combine(Results, Class, "accepts.txt")));
        Assert.Equal(
            [
                new Accept(Id(1), "demo/a", "JAM-901", Accepts.Accepted),
                new Accept(Id(2), "demo/a", "JAM-901", Accepts.Accepted),
                new Accept(Id(3), "demo/a", "JAM-902", Accepts.NotARegression),
            ],
            accepts.Entries);
    }

    [Fact]
    public async Task A_marker_for_an_unknown_class_stops_the_decisions()
    {
        Nights((1, "regression", "pass"));
        var linear = new FakeLinear();
        linear.Add("JAM-901", Regression, "canceled", [], [new BenchMarker(Id(1), "no-such-class", "demo/a").Line()]);
        await Assert.ThrowsAsync<InvalidDataException>(
            () => new BenchTriage(linear, TextWriter.Null, Repo).RecordDecisionsAsync(Results, CancellationToken.None));
    }

    private sealed class FakeLinear : IBenchLinear
    {
        public List<LinearTicket> Tickets { get; } = [];
        public List<(string, string)> Relations { get; } = [];
        public List<string> Uploads { get; } = [];
        public List<string> CreatedLabels { get; private set; } = [];
        public int Reads { get; private set; }

        public void Add(string identifier, string title, string state, IReadOnlyList<string> labels, IReadOnlyList<string> comments) =>
            Tickets.Add(new LinearTicket(identifier, identifier, title, $"https://linear.app/x/{identifier}", state, labels, comments));

        public Task<LinearParent> GetParentAsync(string identifier, CancellationToken ct)
        {
            Assert.Equal(BenchTriage.Parent, identifier);
            return Task.FromResult(new LinearParent("p", identifier, "team", "project"));
        }

        public Task<IReadOnlyList<LinearTicket>> ListChildrenAsync(string parentIdentifier, string titlePrefix, CancellationToken ct)
        {
            Reads++;
            return Task.FromResult<IReadOnlyList<LinearTicket>>(Tickets.Where(t => t.Title.StartsWith(titlePrefix, StringComparison.Ordinal)).ToList());
        }

        public Task<IReadOnlyList<string>> LabelIdsAsync(IReadOnlyList<string> names, CancellationToken ct) =>
            Task.FromResult<IReadOnlyList<string>>(names.ToList());

        public Task<LinearTicket> CreateIssueAsync(LinearParent parent, string title, string description, IReadOnlyList<string> labelIds, CancellationToken ct)
        {
            CreatedLabels = labelIds.ToList();
            var id = $"JAM-{1000 + Tickets.Count(t => t.Identifier.StartsWith("JAM-1", StringComparison.Ordinal) && t.Identifier.Length == 8)}";
            var ticket = new LinearTicket(id, id, title, "u", "backlog", labelIds, []);
            Tickets.Add(ticket);
            return Task.FromResult(ticket);
        }

        public Task RelateAsync(string issueId, string relatedIssueId, CancellationToken ct)
        {
            Relations.Add((issueId, relatedIssueId));
            return Task.CompletedTask;
        }

        public Task CreateCommentAsync(string issueId, string body, CancellationToken ct)
        {
            var i = Tickets.FindIndex(t => t.Id == issueId);
            Tickets[i] = Tickets[i] with { CommentBodies = [.. Tickets[i].CommentBodies, body] };
            return Task.CompletedTask;
        }

        public Task UploadAttachmentAsync(string issueId, string title, string fileName, string contentType, byte[] content, CancellationToken ct)
        {
            Assert.Equal("image/png", contentType);
            Assert.Equal(0x89, content[0]);
            Uploads.Add(title);
            return Task.CompletedTask;
        }
    }
}
