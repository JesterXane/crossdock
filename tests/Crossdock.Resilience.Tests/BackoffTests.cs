namespace Crossdock.Resilience.Tests;

/// <summary>The shared backoff, with the same cases as arch-resilience's policy.rs.</summary>
public sealed class BackoffTests
{
    [Fact]
    public void Backoff_is_exact_and_capped()
    {
        Assert.Equal([100L, 200, 400, 800, 1_000, 1_000], Enumerable.Range(0, 6).Select(k => Backoff.Ms(100, 1_000, 200, k)));
        // 100 × 1.5^k, floored once at the end: 100, 150, 225, 337 (337.5), 506 (506.25), 759 (759.375).
        Assert.Equal([100L, 150, 225, 337, 506, 759], Enumerable.Range(0, 6).Select(k => Backoff.Ms(100, 10_000, 150, k)));
        // The largest values the catalog allows do not overflow.
        Assert.Equal(3_600_000, Backoff.Ms(3_600_000, 3_600_000, 1_000, 9));
        Assert.Equal(0, Backoff.Ms(0, 0, 1_000, 9));
    }

    [Fact]
    public void Full_jitter_is_from_zero_to_the_backoff()
    {
        var x = Xoshiro256StarStar.FromSeed(3);
        var waits = Enumerable.Range(0, 10_000).Select(_ => Backoff.FullJitter(1_000, x)).ToList();
        Assert.All(waits, w => Assert.InRange(w, 0, 1_000));
        Assert.InRange(waits.Average(), 450, 550);
        Assert.Equal(0, Backoff.FullJitter(0, x));
    }
}
