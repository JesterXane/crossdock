using Crossdock.Messaging.Groups.Retries;

namespace Crossdock.Messaging.Tests;

/// <summary>A retry jitter that always returns the same fraction: 0 waits nothing, just under 1 waits the whole backoff.</summary>
internal sealed class FixedJitter(double fraction) : IRetryJitter
{
    /// <summary>No wait: a failed message is delivered again at once.</summary>
    public static FixedJitter None { get; } = new(0);

    /// <summary>The whole backoff: 1, 2, 4, 8 s with the default policy.</summary>
    public static FixedJitter Full { get; } = new(Math.BitDecrement(1.0));

    public double NextDouble() => fraction;
}

/// <summary>A seeded random jitter that records every fraction it returned.</summary>
internal sealed class SeededJitter(int seed) : IRetryJitter
{
    private readonly Random _random = new(seed);
    private readonly Lock _lock = new();

    public double NextDouble()
    {
        lock (_lock)
            return _random.NextDouble();
    }
}
