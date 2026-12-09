namespace Crossdock.PostMerge.Tests;

/// <summary>nightly-failure: a scheduled run's failure becomes a Linear ticket, looked at the next day.</summary>
public class NightlyFailureTests
{
    private const string Run = "https://github.com/o/r/actions/runs/7";

    // The shape of `gh run view --json jobs`.
    private const string Jobs = """
        {"jobs":[
          {"name":"Plan the runners","conclusion":"success","url":"u0","steps":[{"name":"Runners","conclusion":"success"}]},
          {"name":"Bench (Linux x86_64)","conclusion":"failure","url":"u1","steps":[{"name":"Benchmarks","conclusion":"success"},{"name":"Verdict","conclusion":"failure"}]},
          {"name":"Bench (Windows x86_64)","conclusion":"failure","url":"u2","steps":[{"name":"Build","conclusion":"failure"},{"name":"Verdict","conclusion":"skipped"}]},
          {"name":"Store the results","conclusion":"skipped","url":"u3","steps":[]}
        ]}
        """;

    [Fact]
    public void A_job_failing_only_in_an_ignored_step_is_left_to_its_own_ticket()
    {
        var failed = NightlyFailure.FailedJobs(Jobs, ["Verdict"]);
        var job = Assert.Single(failed);
        Assert.Equal("Bench (Windows x86_64)", job.Name);
        Assert.Equal(["Build"], job.FailedSteps);
        Assert.Equal(2, NightlyFailure.FailedJobs(Jobs, []).Count);
    }

    [Fact]
    public async Task A_failure_opens_a_ticket_then_comments_and_a_repeat_adds_nothing()
    {
        var linear = new FakeLinear();
        var nightly = new NightlyFailure(linear, TextWriter.Null);
        var failed = NightlyFailure.FailedJobs(Jobs, ["Verdict"]);

        Assert.True(await nightly.FileAsync("CrossDB benchmarks", Run, failed, CancellationToken.None));
        Assert.False(await nightly.FileAsync("CrossDB benchmarks", Run, failed, CancellationToken.None));
        Assert.True(await nightly.FileAsync("CrossDB benchmarks", Run + "8", failed, CancellationToken.None));

        var ticket = Assert.Single(linear.Tickets);
        Assert.Equal("DB nightly failed: CrossDB benchmarks", ticket.Title);
        Assert.Equal(["Bug"], linear.CreatedLabels);
        Assert.Equal(2, ticket.CommentBodies.Count);
        Assert.Contains("[Bench (Windows x86_64)](u2): \"Build\"", ticket.CommentBodies[0]);
        Assert.Contains(Run, ticket.CommentBodies[0]);
    }

    [Fact]
    public async Task A_failure_after_the_ticket_closed_opens_a_new_related_one_and_nothing_failed_files_nothing()
    {
        var linear = new FakeLinear();
        linear.Add("JAM-900", NightlyFailure.Title("CrossDB nightly"), "completed", [], ["old"]);
        var nightly = new NightlyFailure(linear, TextWriter.Null);

        Assert.False(await nightly.FileAsync("CrossDB nightly", Run, [], CancellationToken.None));
        Assert.Equal(0, linear.Reads);
        Assert.True(await nightly.FileAsync("CrossDB nightly", Run, [new FailedJob("Miri", "u", ["Miri"])], CancellationToken.None));

        Assert.Equal(2, linear.Tickets.Count);
        Assert.Equal([("JAM-1000", "JAM-900")], linear.Relations);
    }
}
