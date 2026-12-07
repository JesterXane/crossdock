using System.Globalization;

namespace Crossdock.Messaging.Groups.Retries;

/// <summary>
/// How a subscription retries a message that fails (messaging_subscription_retry_policies; every subscription has a row).
/// A failed attempt is a nack or a visibility-timeout expiry. After <see cref="MaxAttempts"/> failed attempts the message
/// goes to the subscription's dead-letter queue and its key is parked. Between attempts the message waits a random time
/// from 0 to the backoff (full jitter); the backoff starts at <see cref="InitialBackoffMs"/> and is multiplied by
/// <see cref="BackoffMultiplier"/> after each failure, up to <see cref="MaxBackoffMs"/>. The defaults are the approved MSG 5
/// values: 5 attempts, 1 s doubling, capped at 60 s.
/// </summary>
internal sealed record RetryPolicy
{
    public const int DefaultMaxAttempts = 5;
    public const long DefaultInitialBackoffMs = 1_000;
    public const double DefaultBackoffMultiplier = 2.0;
    public const long DefaultMaxBackoffMs = 60_000;

    /// <summary>The most attempts a policy allows.</summary>
    public const int MaxMaxAttempts = 1_000;

    /// <summary>The largest multiplier a policy allows.</summary>
    public const double MaxMultiplier = 10.0;

    /// <summary>The longest backoff a policy allows: one day.</summary>
    public const long MaxBackoffLimitMs = 24L * 60 * 60 * 1000;

    public static RetryPolicy Default { get; } = new();

    /// <summary>How many failed attempts a message gets before it is dead-lettered (1 to 1,000).</summary>
    public int MaxAttempts { get; init; } = DefaultMaxAttempts;

    /// <summary>The backoff after the first failed attempt, in milliseconds (0 to the maximum backoff).</summary>
    public long InitialBackoffMs { get; init; } = DefaultInitialBackoffMs;

    /// <summary>What the backoff is multiplied by after each further failed attempt (1 to 10; 1 keeps it constant).</summary>
    public double BackoffMultiplier { get; init; } = DefaultBackoffMultiplier;

    /// <summary>The cap on the backoff, in milliseconds (at most one day).</summary>
    public long MaxBackoffMs { get; init; } = DefaultMaxBackoffMs;

    public IReadOnlyList<string> Validate()
    {
        var problems = new List<string>();
        if (MaxAttempts is < 1 or > MaxMaxAttempts)
            problems.Add(string.Create(CultureInfo.InvariantCulture, $"the most attempts must be from 1 to {MaxMaxAttempts:N0}."));
        if (InitialBackoffMs < 0)
            problems.Add("the initial backoff must not be negative.");
        if (!(BackoffMultiplier >= 1 && BackoffMultiplier <= MaxMultiplier))
            problems.Add(string.Create(CultureInfo.InvariantCulture, $"the backoff multiplier must be from 1 to {MaxMultiplier:0}."));
        if (MaxBackoffMs < InitialBackoffMs || MaxBackoffMs > MaxBackoffLimitMs)
            problems.Add(string.Create(CultureInfo.InvariantCulture, $"the maximum backoff must be from the initial backoff to {MaxBackoffLimitMs:N0} ms."));
        return problems;
    }

    /// <summary>
    /// The backoff after <paramref name="failedAttempts"/> failed attempts (1 or more): initial × multiplier^(failed − 1),
    /// capped at the maximum. The wait is a random time from 0 to this (see <see cref="RetryBackoff"/>).
    /// </summary>
    public long BackoffMs(int failedAttempts)
    {
        ArgumentOutOfRangeException.ThrowIfLessThan(failedAttempts, 1);
        var backoff = InitialBackoffMs * Math.Pow(BackoffMultiplier, failedAttempts - 1);
        return backoff >= MaxBackoffMs || double.IsInfinity(backoff) ? MaxBackoffMs : (long)backoff;
    }
}

/// <summary>The random part of a retry wait. Replaced in tests and demos by a seeded or fixed source.</summary>
internal interface IRetryJitter
{
    /// <summary>A random number from 0 (included) to 1 (excluded).</summary>
    double NextDouble();
}

/// <summary>The app's jitter: <see cref="Random.Shared"/>.</summary>
internal sealed class SharedRandomJitter : IRetryJitter
{
    public double NextDouble() => Random.Shared.NextDouble();
}

/// <summary>Exponential backoff with full jitter (AWS's "full jitter"): the wait is uniform from 0 to the backoff, both included.</summary>
internal static class RetryBackoff
{
    /// <summary>How long a message waits after <paramref name="failedAttempts"/> failed attempts, in milliseconds.</summary>
    public static long WaitMs(RetryPolicy policy, int failedAttempts, IRetryJitter jitter)
    {
        var backoff = policy.BackoffMs(failedAttempts);
        if (backoff == 0)
            return 0;
        var wait = (long)Math.Floor(jitter.NextDouble() * (backoff + 1));
        return Math.Clamp(wait, 0, backoff);
    }
}
