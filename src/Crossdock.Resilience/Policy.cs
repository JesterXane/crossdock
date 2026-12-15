namespace Crossdock.Resilience;

// A resilience policy's values (wiki ARCH-Resilience-Policy-Format, "The policy catalog, format 1"), the shapes
// Policies.g.cs is generated into (decision 13). The Rust twin is arch-resilience's policy.rs.

/// <summary>The bulkhead stage (Resilience4j's SemaphoreBulkhead).</summary>
public sealed record BulkheadStage(int MaxConcurrent, long MaxWaitMs);

/// <summary>The breaker's sliding window: the last N outcomes, or the outcomes of the last N seconds.</summary>
public sealed record BreakerWindow
{
    private BreakerWindow(bool countBased, int size)
    {
        IsCount = countBased;
        Size = size;
    }

    /// <summary>Whether the window counts outcomes; otherwise it counts seconds, in one-second buckets.</summary>
    public bool IsCount { get; }

    /// <summary>The number of outcomes, or of seconds.</summary>
    public int Size { get; }

    public static BreakerWindow Count(int outcomes) => new(true, outcomes);

    public static BreakerWindow TimeSeconds(int seconds) => new(false, seconds);
}

/// <summary>The circuit breaker stage (Resilience4j's CircuitBreaker). Rates are percents from 1 to 100.</summary>
public sealed record BreakerStage(
    BreakerWindow Window,
    int MinimumCalls,
    int FailureRate,
    int SlowCallRate,
    long SlowCallDurationMs,
    long OpenWaitMs,
    int HalfOpenCalls);

/// <summary>
/// The retry stage, with full jitter (format 1's only kind). <see cref="MultiplierHundredths"/> is the multiplier in
/// hundredths: 200 is ×2.
/// </summary>
public sealed record RetryStage(int MaxAttempts, long InitialBackoffMs, long MaxBackoffMs, int MultiplierHundredths);

/// <summary>The retry budget (Finagle's RetryBudget, in integer arithmetic, decision 27).</summary>
public sealed record BudgetStage(int Percent, int MinPerSecond, int WindowSeconds);

/// <summary>One policy. A stage that is null is off.</summary>
public sealed record ResiliencePolicy
{
    public required string Name { get; init; }

    public long? AttemptTimeoutMs { get; init; }

    public BulkheadStage? Bulkhead { get; init; }

    public BreakerStage? Breaker { get; init; }

    public RetryStage? Retry { get; init; }

    public BudgetStage? Budget { get; init; }
}
