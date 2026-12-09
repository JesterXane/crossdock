using Crossdock.PostMerge;
using Crossdock.PostMerge.Linear;

// Usage:
//   check        --repo-root <dir>   read-only Linear preflight
//   publish-wiki --repo-root <dir> --wiki-dir <dir>
//   wrap-up      --repo-root <dir>
//   bench-decisions --results <dir>                 closed bench tickets -> accept records (DB 9 decision 40, step 1)
//   bench-triage    --results <dir> --new <dir>     open or update bench tickets for the new runs (step 3)
//   nightly-failure --workflow <name> --run-url <url> --jobs <file> [--ignore-step <name>]
//                   a scheduled run's failed jobs (from `gh run view --json jobs`) -> its Linear ticket
// Merge facts come from environment variables set by .github/workflows/post-merge.yml.

if (args.Length == 0)
    return Fail("Expected a command: publish-wiki or wrap-up.");

var options = ParseOptions(args[1..]);
var repoRoot = Path.GetFullPath(options.GetValueOrDefault("repo-root", "."));
var repoUrl = Env("REPO_URL");

try
{
    switch (args[0])
    {
        case "publish-wiki":
            var history = new GitHistory(repoRoot).Log("HEAD");
            var log = ProgressLog.Render(
                ProofDocument.LoadAll(Path.Combine(repoRoot, "docs", "proof")), history, repoUrl, Env("LINEAR_ISSUE_BASE_URL"));
            foreach (var page in WikiPublisher.Publish(repoRoot, Path.GetFullPath(options["wiki-dir"]), log))
                Console.WriteLine($"wiki: wrote {page}");
            return 0;

        case "check":
        case "wrap-up":
            var ticket = TicketKey.Resolve(Env("PR_HEAD_REF"), Env("PR_TITLE"));
            if (ticket is null)
            {
                Console.WriteLine("No ticket key in the branch name or PR title; nothing to wrap up in Linear.");
                return 0;
            }

            if (args[0] == "check")
            {
                using var checkHttp = new HttpClient { Timeout = TimeSpan.FromSeconds(60) };
                await new WrapUp(new LinearApi(checkHttp, Env("LINEAR_API_KEY")), Console.Out).CheckAsync(ticket, CancellationToken.None);
                return 0;
            }

            var proofPath = ProofDocument.PathFor(repoRoot, ticket);
            if (!File.Exists(proofPath))
                return Fail($"{ticket}: docs/proof/{ticket}.md is missing on main. Every ticket needs a proof-of-done document.");

            var merge = new MergeContext(
                ticket,
                int.Parse(Env("PR_NUMBER")),
                Env("PR_URL"),
                Env("MERGE_SHA"),
                Env("MERGED_BY"),
                DateTimeOffset.Parse(Env("MERGED_AT")),
                repoUrl);

            using (var http = new HttpClient { Timeout = TimeSpan.FromSeconds(60) })
            {
                var wrapUp = new WrapUp(
                    new LinearApi(http, Env("LINEAR_API_KEY")), Console.Out, path => File.Exists(Path.Combine(repoRoot, path)));
                await wrapUp.RunAsync(merge, ProofDocument.Parse(File.ReadAllText(proofPath)), CancellationToken.None);
            }
            return 0;

        case "bench-decisions":
        case "bench-triage":
            using (var http = new HttpClient { Timeout = TimeSpan.FromSeconds(60) })
            {
                var triage = new BenchTriage(new LinearApi(http, Env("LINEAR_API_KEY")), Console.Out, repoUrl);
                var results = Path.GetFullPath(options["results"]);
                if (args[0] == "bench-decisions")
                    Console.WriteLine($"bench-decisions: {await triage.RecordDecisionsAsync(results, CancellationToken.None)} accept records added");
                else
                    Console.WriteLine($"bench-triage: {await triage.FileTicketsAsync(results, Path.GetFullPath(options["new"]), CancellationToken.None)} runs added to tickets");
            }
            return 0;

        case "nightly-failure":
            using (var http = new HttpClient { Timeout = TimeSpan.FromSeconds(60) })
            {
                var ignored = options.TryGetValue("ignore-step", out var step) ? new[] { step } : [];
                var failed = NightlyFailure.FailedJobs(File.ReadAllText(options["jobs"]), ignored);
                await new NightlyFailure(new LinearApi(http, Env("LINEAR_API_KEY")), Console.Out)
                    .FileAsync(options["workflow"], options["run-url"], failed, CancellationToken.None);
            }
            return 0;

        default:
            return Fail($"Unknown command '{args[0]}'.");
    }
}
catch (Exception ex)
{
    return Fail(ex.Message);
}

static Dictionary<string, string> ParseOptions(string[] args)
{
    var options = new Dictionary<string, string>();
    for (var i = 0; i + 1 < args.Length; i += 2)
        options[args[i].TrimStart('-')] = args[i + 1];
    return options;
}

static string Env(string name) =>
    Environment.GetEnvironmentVariable(name) is { Length: > 0 } value
        ? value
        : throw new InvalidOperationException($"Environment variable {name} is not set.");

static int Fail(string message)
{
    Console.Error.WriteLine($"::error::{message}");
    return 1;
}
