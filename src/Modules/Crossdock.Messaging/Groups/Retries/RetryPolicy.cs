using System.Globalization;
using Crossdock.Resilience;

namespace Crossdock.Messaging.Groups.Retries;

/// <summary>
/// How a subscription retries a message that fails (messaging_subscription_retry_policies; every subscription has a row).
/// A failed attempt is a nack or a visibility-timeout expiry. After <see cref="MaxAttempts"/> failed attempts the message
/// goes to the subscription's dead-letter queue and its key is parked. Between attempts the message waits a random time
/// from 0 to the backoff (full jitter); the backoff starts at <see cref="InitialBackoffMs"/> and is multiplied by
/// <see cref="BackoffMultiplier"/> (in hundredths) after each failure, up to <see cref="MaxBackoffMs"/>. The defaults are
/// the approved MSG 5 values: 5 attempts, 1 s doubling, capped at 60 s. Since ARCH 13 (decision 31) the backoff and the
/// jitter are the shared ones of <see cref="Backoff"/>, exact in integers, the same as the resilience pipeline's.
/// </summary>
internal sealed record RetryPolicy
{
    public const int DefaultMaxAttempts = 5;
    public const long DefaultInitialBackoffMs = 1_000;
    public const int DefaultBackoffMultiplier = 200;
    public const long DefaultMaxBackoffMs = 60_000;

    /// <summary>The most attempts a policy allows.</summary>
    public const int MaxMaxAttempts = 1_000;

    /// <summary>The smallest multiplier a policy allows, in hundredths (×1: a constant backoff).</summary>
    public const int MinMultiplier = 100;

    /// <summary>The largest multiplier a policy allows, in hundredths (×10).</summary>
    public const int MaxMultiplier = 1_000;

    /// <summary>The longest backoff a policy allows: one day.</summary>
    public const long MaxBackoffLimitMs = 24L * 60 * 60 * 1000;

    public static RetryPolicy Default { get; } = new();

    /// <summary>How many failed attempts a message gets before it is dead-lettered (1 to 1,000).</summary>
    public int MaxAttempts { get; init; } = DefaultMaxAttempts;

    /// <summary>The backoff after the first failed attempt, in milliseconds (0 to the maximum backoff).</summary>
    public long InitialBackoffMs { get; init; } = DefaultInitialBackoffMs;

    /// <summary>
    /// What the backoff is multiplied by after each further failed attempt, in hundredths (100 to 1,000: 200 is ×2, and
    /// 100 keeps it constant).
    /// </summary>
    public int BackoffMultiplier { get; init; } = DefaultBackoffMultiplier;

    /// <summary>The cap on the backoff, in milliseconds (at most one day).</summary>
    public long MaxBackoffMs { get; init; } = DefaultMaxBackoffMs;

    public IReadOnlyList<string> Validate()
    {
        var problems = new List<string>();
        if (MaxAttempts is < 1 or > MaxMaxAttempts)
            problems.Add(string.Create(CultureInfo.InvariantCulture, $"the most attempts must be from 1 to {MaxMaxAttempts:N0}."));
        if (InitialBackoffMs < 0)
            problems.Add("the initial backoff must not be negative.");
        if (BackoffMultiplier is < MinMultiplier or > MaxMultiplier)
            problems.Add(string.Create(CultureInfo.InvariantCulture, $"the backoff multiplier must be from {MinMultiplier} to {MaxMultiplier:N0} hundredths."));
        if (MaxBackoffMs < InitialBackoffMs || MaxBackoffMs > MaxBackoffLimitMs)
            problems.Add(string.Create(CultureInfo.InvariantCulture, $"the maximum backoff must be from the initial backoff to {MaxBackoffLimitMs:N0} ms."));
        return problems;
    }

    /// <summary>
    /// The backoff after <paramref name="failedAttempts"/> failed attempts (1 or more): the shared
    /// <see cref="Backoff.Ms(long, long, int, int)"/> with k = failed − 1, that is
    /// <c>min(max, floor(initial × m^k / 100^k))</c>. The wait is a random time from 0 to this (see <see cref="RetryBackoff"/>).
    /// </summary>
    public long BackoffMs(int failedAttempts)
    {
        ArgumentOutOfRangeException.ThrowIfLessThan(failedAttempts, 1);
        return Backoff.Ms(InitialBackoffMs, MaxBackoffMs, BackoffMultiplier, failedAttempts - 1);
    }
}

/// <summary>
/// The app's jitter source: one <see cref="Xoshiro256StarStar"/> seeded from the OS, drawn from under a lock (the
/// generator is not thread-safe, and every group shares this source). Tests and demos replace it with a seeded or fixed one.
/// </summary>
internal sealed class SharedRandomJitter : IJitterSource
{
    private readonly Xoshiro256StarStar _random = Xoshiro256StarStar.FromOs();

    public ulong InRange(ulong low, ulong high)
    {
        lock (_random)
            return _random.InRange(low, high);
    }
}

/// <summary>Exponential backoff with full jitter (AWS's "full jitter"): the wait is uniform from 0 to the backoff, both included.</summary>
internal static class RetryBackoff
{
    /// <summary>How long a message waits after <paramref name="failedAttempts"/> failed attempts, in milliseconds.</summary>
    public static long WaitMs(RetryPolicy policy, int failedAttempts, IJitterSource jitter) =>
        Backoff.FullJitter(policy.BackoffMs(failedAttempts), jitter);
}
