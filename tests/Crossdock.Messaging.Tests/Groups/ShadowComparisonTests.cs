using System.Text;
using Crossdock.Messaging.Groups.Shadows;
using Crossdock.Messaging.Storage;

namespace Crossdock.Messaging.Tests.Groups;

/// <summary>MSG 6 shadow comparison: live and shadow results joined by source position and compared byte for byte.</summary>
public sealed class ShadowComparisonTests
{
    private static readonly Guid Topic = Guid.Parse("0193f5a0-0000-7000-8000-000000000001");
    private static readonly Guid Partition = Guid.Parse("0193f5a0-0000-7000-8000-000000000002");

    private static HandlerResult Result(long offset, string value, long at, params (string Name, string Value)[] headers) =>
        new(new SourcePosition(Topic, Partition, offset), Encoding.UTF8.GetBytes($"k{offset}"), Encoding.UTF8.GetBytes(value),
            [.. headers.Select(h => new RecordHeader(h.Name, Encoding.UTF8.GetBytes(h.Value)))], at);

    [Fact]
    public void The_report_counts_matches_and_lists_mismatches_with_both_values_missing_and_extra()
    {
        HandlerResult[] live = [Result(0, "ok", 100), Result(1, "total=10", 110), Result(2, "ok", 120)];
        HandlerResult[] shadow = [Result(0, "ok", 105), Result(1, "total=11", 130), Result(3, "ok", 140)];

        var report = ShadowComparison.Compare(live, shadow);

        Assert.Equal(1, report.Matches);
        var mismatch = Assert.Single(report.Mismatches);
        Assert.Equal(1, mismatch.Source.Offset);
        Assert.Equal(("total=10", "total=11"), (Encoding.UTF8.GetString(mismatch.Live.Value!), Encoding.UTF8.GetString(mismatch.Shadow.Value!)));
        Assert.Equal(2, Assert.Single(report.Missing).Source.Offset);
        Assert.Equal(3, Assert.Single(report.Extra).Source.Offset);
        Assert.Equal(new ShadowLatency(2, 5, 5, 20, 20, 12.5), report.Latency);
        Assert.Equal(0, report.Duplicates);
    }

    [Fact]
    public void Headers_in_the_ignore_list_do_not_count_and_every_other_header_must_be_identical_in_order()
    {
        var live = Result(0, "v", 0, ("trace-id", "a"), ("type", "pick"));
        var traceDiffers = Result(0, "v", 0, ("trace-id", "b"), ("type", "pick"));
        var reordered = Result(0, "v", 0, ("type", "pick"), ("trace-id", "a"));
        var caseDiffers = Result(0, "v", 0, ("Trace-Id", "a"), ("type", "pick"));

        Assert.Equal(0, ShadowComparison.Compare([live], [traceDiffers]).Matches);
        Assert.Equal(1, ShadowComparison.Compare([live], [traceDiffers], ["trace-id"]).Matches);
        Assert.Equal(0, ShadowComparison.Compare([live], [reordered]).Matches);
        Assert.Equal(1, ShadowComparison.Compare([live], [reordered], ["trace-id"]).Matches);
        Assert.Equal(0, ShadowComparison.Compare([live], [caseDiffers], ["trace-id"]).Matches);
    }

    [Fact]
    public void A_null_key_or_value_equals_only_a_null_one()
    {
        var a = Result(0, "v", 0) with { Key = null };
        var b = Result(0, "v", 0) with { Key = [] };

        Assert.Single(ShadowComparison.Compare([a], [b]).Mismatches);
        Assert.Equal(1, ShadowComparison.Compare([a], [a with { }]).Matches);
    }

    [Fact]
    public void A_source_answered_twice_counts_once_with_its_last_result()
    {
        HandlerResult[] live = [Result(0, "first", 10), Result(0, "second", 20)];
        HandlerResult[] shadow = [Result(0, "second", 25)];

        var report = ShadowComparison.Compare(live, shadow);

        Assert.Equal((1, 1), (report.Matches, report.Duplicates));
        Assert.Equal(5, report.Latency.MaxMs);
    }

    [Fact]
    public void Empty_inputs_give_an_empty_report()
    {
        var report = ShadowComparison.Compare([], []);

        Assert.Equal((0, 0, 0, 0, 0), (report.Matches, report.Mismatches.Count, report.Missing.Count, report.Extra.Count, report.Latency.Count));
    }
}
