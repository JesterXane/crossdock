namespace Crossdock.Tests;

// JAM-7: proves CI turns red on a failing test. Reverted in the next commit.
public class DeliberateFailureTests
{
    [Fact]
    public void Fails_on_purpose_to_prove_CI_turns_red() =>
        Assert.Fail("Deliberate failure for JAM-7.");
}
