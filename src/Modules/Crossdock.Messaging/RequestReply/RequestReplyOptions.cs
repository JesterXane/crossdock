using System.Globalization;
using Crossdock.Messaging.Storage;

namespace Crossdock.Messaging.RequestReply;

/// <summary>
/// MSG 8 settings. <see cref="MaxTimeout"/> caps every request's timeout (there is no default timeout and no waiting
/// forever); <see cref="InboxSessionTimeout"/> is how long an inbox lives without a heartbeat. An ended wait is remembered
/// for <see cref="KeepEnded"/> (the max timeout), so a reply that late is still told apart as late; after that it is
/// unmatched. <see cref="InstanceId"/> names this process's default requester instance (null: one is generated at startup).
/// </summary>
internal sealed record RequestReplyOptions(TimeSpan MaxTimeout, TimeSpan InboxSessionTimeout, string? InstanceId = null)
{
    public static readonly TimeSpan DefaultMaxTimeout = TimeSpan.FromMinutes(5);
    public static readonly TimeSpan DefaultInboxSessionTimeout = TimeSpan.FromSeconds(45);

    /// <summary>The longest an instance id may be (it is stored in messaging_reply_inboxes).</summary>
    public const int MaxInstanceIdLength = 249;

    public static RequestReplyOptions Default { get; } = new(DefaultMaxTimeout, DefaultInboxSessionTimeout);

    /// <summary>How long an ended wait is remembered: the max timeout.</summary>
    public TimeSpan KeepEnded => MaxTimeout;

    /// <summary>How long a reply stays in an inbox: the max timeout plus the keep window.</summary>
    public TimeSpan InboxRetention => MaxTimeout + KeepEnded;

    /// <summary>
    /// An inbox's log: one partition (matching is by correlation id), delete cleanup, every append on disk before it is
    /// acknowledged, segments rolled and deleted on the retention window.
    /// </summary>
    public LogConfig InboxConfig
    {
        get
        {
            var retentionMs = (long)InboxRetention.TotalMilliseconds;
            return LogConfig.Default with
            {
                CleanupPolicy = CleanupPolicy.Delete,
                RetentionMs = retentionMs,
                RetentionBytes = null,
                SegmentMs = retentionMs,
                SegmentBytes = 16 * 1024 * 1024,
                FsyncPolicy = FsyncPolicy.BeforeAcknowledgement,
            };
        }
    }

    /// <summary>What is wrong with a timeout; null when it is valid (a positive whole number of milliseconds, at most the maximum).</summary>
    public string? TimeoutProblem(TimeSpan timeout)
    {
        if (timeout <= TimeSpan.Zero)
            return $"A request's timeout must be positive; it is {Text(timeout)}.";
        if (timeout.Ticks % TimeSpan.TicksPerMillisecond != 0)
            return $"A request's timeout must be a whole number of milliseconds; it is {Text(timeout)}.";
        return timeout > MaxTimeout ? $"A request's timeout is at most {Text(MaxTimeout)} (Messaging:Rpc:MaxTimeout); it is {Text(timeout)}." : null;
    }

    private static string Text(TimeSpan value) => value.ToString("c", CultureInfo.InvariantCulture);

    /// <summary>A configured duration ("c" format, for example 00:05:00), or <paramref name="fallback"/> when it is not set.</summary>
    internal static TimeSpan ParseDuration(string? configured, string key, TimeSpan fallback)
    {
        if (string.IsNullOrWhiteSpace(configured))
            return fallback;
        if (!TimeSpan.TryParseExact(configured, "c", CultureInfo.InvariantCulture, out var value) || value <= TimeSpan.Zero
            || value.Ticks % TimeSpan.TicksPerMillisecond != 0)
        {
            throw new InvalidOperationException($"{key} must be a positive duration of whole milliseconds, like 00:05:00; it is '{configured}'.");
        }

        return value;
    }
}
