namespace Crossdock.PostMerge.Tests;

public class TicketKeyTests
{
    [Theory]
    [InlineData("jamesgodowns21/jam-46-automate-post-merge-wrap-up-and-linear", "JAM-46")]
    [InlineData("jamesgodowns21/jam-5-01-create-the-public-github-repo", "JAM-5")]
    [InlineData("jam-7", "JAM-7")]
    public void FromBranch_reads_Linear_branch_names(string branch, string expected) =>
        Assert.Equal(expected, TicketKey.FromBranch(branch));

    [Theory]
    [InlineData("dependabot/nuget/xunit-2.9.4")]
    [InlineData("main")]
    public void FromBranch_returns_null_without_a_key(string branch) =>
        Assert.Null(TicketKey.FromBranch(branch));

    [Fact]
    public void Resolve_falls_back_to_the_PR_title() =>
        Assert.Equal("JAM-45", TicketKey.Resolve("some-branch", "JAM-45: Guard main"));

    [Fact]
    public void Number_returns_the_numeric_part() =>
        Assert.Equal(46, TicketKey.Number("JAM-46"));
}
