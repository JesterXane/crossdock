namespace Crossdock.Messaging.Scheduling;

/// <summary>
/// Time to live (MSG 7). A message's absolute expiry is stamped when the broker appends it to its target: the broker's
/// append time (for a delayed message, its release time) plus the TTL. When both the message and its queue or topic set a
/// TTL, the shorter wins. A producer's own timestamp plays no part.
/// </summary>
internal static class TimeToLive
{
    /// <summary>The TTL in force: the shorter of the two, or whichever is set; null when neither is.</summary>
    public static long? Effective(long? messageTtlMs, long? settingTtlMs) =>
        (messageTtlMs, settingTtlMs) switch
        {
            ({ } message, { } setting) => Math.Min(message, setting),
            ({ } message, null) => message,
            (null, { } setting) => setting,
            _ => null,
        };

    /// <summary>
    /// The absolute expiry (Unix ms) of a message appended at <paramref name="appendedAtMs"/> by the broker's clock; null
    /// when no TTL applies. Saturates at <see cref="long.MaxValue"/> instead of overflowing.
    /// </summary>
    public static long? ExpiresAt(long appendedAtMs, long? messageTtlMs, long? settingTtlMs) =>
        Effective(messageTtlMs, settingTtlMs) is { } ttl
            ? (ttl > long.MaxValue - appendedAtMs ? long.MaxValue : appendedAtMs + ttl)
            : null;

    /// <summary>True when a message with this expiry has expired at <paramref name="nowMs"/>: at its expiry, not after.</summary>
    public static bool IsExpired(long? expiresAtMs, long nowMs) => expiresAtMs is { } at && nowMs >= at;

    /// <summary>What is wrong with a TTL; null when it is valid (a positive number of milliseconds).</summary>
    public static string? Validate(long ttlMs) => ttlMs > 0 ? null : $"A time to live must be positive; it is {ttlMs} ms.";
}
