using Crossdock.Resilience;

namespace Crossdock.Messaging.Tests;

/// <summary>A jitter source that always draws the same end of its range: the low end waits nothing, the high end the whole backoff.</summary>
internal sealed class FixedJitter(bool high) : IJitterSource
{
    /// <summary>No wait: a failed message is delivered again at once.</summary>
    public static FixedJitter None { get; } = new(false);

    /// <summary>The whole backoff: 1, 2, 4, 8 s with the default policy.</summary>
    public static FixedJitter Full { get; } = new(true);

    public ulong InRange(ulong low, ulong high1) => high ? high1 : low;
}

/// <summary>The shared jitter generator (Xoshiro256**), seeded, drawn from under a lock.</summary>
internal sealed class SeededJitter(ulong seed) : IJitterSource
{
    private readonly Xoshiro256StarStar _random = Xoshiro256StarStar.FromSeed(seed);

    public ulong InRange(ulong low, ulong high)
    {
        lock (_random)
            return _random.InRange(low, high);
    }
}
