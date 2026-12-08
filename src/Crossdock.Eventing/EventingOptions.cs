using System.Globalization;
using Crossdock.Infrastructure.Wire;
using Microsoft.Extensions.Configuration;

namespace Crossdock.Eventing;

/// <summary>
/// MSG 9: how a module's outbox dispatcher runs, read from <c>&lt;Module&gt;:Outbox:*</c> (durations in the "c" format, for example
/// <c>00:00:01</c>). Defaults: poll every second, 500 rows per read, a failed publish holds its aggregate for 100 ms, doubling
/// up to 30 s.
/// </summary>
public sealed record OutboxOptions(string Module, TimeSpan PollInterval, int BatchSize, TimeSpan InitialBackoff, TimeSpan MaxBackoff)
{
    public static readonly TimeSpan DefaultPollInterval = TimeSpan.FromSeconds(1);
    public const int DefaultBatchSize = 500;
    public static readonly TimeSpan DefaultInitialBackoff = TimeSpan.FromMilliseconds(100);
    public static readonly TimeSpan DefaultMaxBackoff = TimeSpan.FromSeconds(30);

    public static OutboxOptions From(string module, IConfiguration? configuration)
    {
        var section = $"{module}:Outbox:";
        var options = new OutboxOptions(
            module,
            EventingSettings.Duration(configuration, section + "PollInterval", DefaultPollInterval),
            EventingSettings.Count(configuration, section + "BatchSize", DefaultBatchSize),
            EventingSettings.Duration(configuration, section + "InitialBackoff", DefaultInitialBackoff),
            EventingSettings.Duration(configuration, section + "MaxBackoff", DefaultMaxBackoff));
        if (options.MaxBackoff < options.InitialBackoff)
            throw new InvalidOperationException($"{section}MaxBackoff must not be below {section}InitialBackoff.");
        return options;
    }

    /// <summary>The hold after <paramref name="failures"/> failed publishes in a row (1 or more): initial × 2^(failures − 1), capped.</summary>
    public TimeSpan Backoff(int failures) => EventingSettings.Backoff(InitialBackoff, MaxBackoff, failures);
}

/// <summary>
/// MSG 9: how a module's event handlers run, read from <c>&lt;Module&gt;:Inbox:*</c>. Defaults: the MSG 5 retry policy's 5
/// attempts, inbox pruning every minute, up to 10 deliveries per poll, each poll waiting up to a second; after an
/// unexpected failure (the database or the broker threw) a runner waits 100 ms, doubling up to 30 s while failures repeat.
/// <see cref="PruneGrace"/> (<c>&lt;Module&gt;:Inbox:PruneGrace</c>): how long after handling a message the inbox keeps it at least,
/// even with no position left; null (the default) for the handler queue's time retention, read from the broker at each
/// prune, so a copy appended but not yet delivered still finds it. A queue that deletes nothing by age keeps every message.
/// </summary>
public sealed record InboxOptions(
    string Module, int MaxAttempts, TimeSpan PruneInterval, int PollBatch, TimeSpan PollWait, TimeSpan InitialBackoff, TimeSpan MaxBackoff, TimeSpan? PruneGrace = null)
{
    public const int DefaultMaxAttempts = 5;

    /// <summary>The most attempts the broker's retry policy allows (MSG 5).</summary>
    public const int MaxMaxAttempts = 1_000;
    public static readonly TimeSpan DefaultPruneInterval = TimeSpan.FromMinutes(1);
    public const int DefaultPollBatch = 10;
    public static readonly TimeSpan DefaultPollWait = TimeSpan.FromSeconds(1);
    public static readonly TimeSpan DefaultInitialBackoff = TimeSpan.FromMilliseconds(100);
    public static readonly TimeSpan DefaultMaxBackoff = TimeSpan.FromSeconds(30);

    public static InboxOptions From(string module, IConfiguration? configuration)
    {
        var section = $"{module}:Inbox:";
        var maxAttempts = EventingSettings.Count(configuration, section + "MaxAttempts", DefaultMaxAttempts);
        if (maxAttempts > MaxMaxAttempts)
            throw new InvalidOperationException($"{section}MaxAttempts must be from 1 to {MaxMaxAttempts} (the broker's retry-policy limit); it is {maxAttempts}.");
        var options = new InboxOptions(
            module,
            maxAttempts,
            EventingSettings.Duration(configuration, section + "PruneInterval", DefaultPruneInterval),
            EventingSettings.Count(configuration, section + "PollBatch", DefaultPollBatch),
            EventingSettings.Duration(configuration, section + "PollWait", DefaultPollWait),
            EventingSettings.Duration(configuration, section + "InitialBackoff", DefaultInitialBackoff),
            EventingSettings.Duration(configuration, section + "MaxBackoff", DefaultMaxBackoff),
            EventingSettings.OptionalDuration(configuration, section + "PruneGrace"));
        if (options.MaxBackoff < options.InitialBackoff)
            throw new InvalidOperationException($"{section}MaxBackoff must not be below {section}InitialBackoff.");
        return options;
    }

    /// <summary>The wait after <paramref name="failures"/> unexpected failures in a row (1 or more): initial × 2^(failures − 1), capped.</summary>
    public TimeSpan Backoff(int failures) => EventingSettings.Backoff(InitialBackoff, MaxBackoff, failures);
}

internal static class EventingSettings
{
    /// <summary>initial × 2^(failures − 1), capped at <paramref name="max"/> (failures is 1 or more).</summary>
    public static TimeSpan Backoff(TimeSpan initial, TimeSpan max, int failures)
    {
        ArgumentOutOfRangeException.ThrowIfLessThan(failures, 1);
        var ticks = initial.Ticks * Math.Pow(2, failures - 1);
        return ticks >= max.Ticks || double.IsInfinity(ticks) ? max : TimeSpan.FromTicks((long)ticks);
    }

    public static TimeSpan Duration(IConfiguration? configuration, string key, TimeSpan fallback)
    {
        var value = configuration?[key];
        if (string.IsNullOrWhiteSpace(value))
            return fallback;
        if (!TimeSpan.TryParseExact(value, "c", CultureInfo.InvariantCulture, out var duration) || duration <= TimeSpan.Zero)
            throw new InvalidOperationException($"{key} must be a positive duration in the \"c\" format (for example 00:00:01); it is '{value}'.");
        return duration;
    }

    /// <summary>A positive "c"-format duration; null when the key is not set.</summary>
    public static TimeSpan? OptionalDuration(IConfiguration? configuration, string key) =>
        string.IsNullOrWhiteSpace(configuration?[key]) ? null : Duration(configuration, key, TimeSpan.Zero);

    public static int Count(IConfiguration? configuration, string key, int fallback)
    {
        var value = configuration?[key];
        if (string.IsNullOrWhiteSpace(value))
            return fallback;
        if (!int.TryParse(value, NumberStyles.None, CultureInfo.InvariantCulture, out var count) || count < 1 || count > 100_000)
            throw new InvalidOperationException($"{key} must be a whole number from 1 to 100,000; it is '{value}'.");
        return count;
    }

    /// <summary>Module and handler names follow the wire-name rules (lowercase letters and digits, parts joined by '.' or '-').</summary>
    public static void ThrowIfInvalidName(string name, string what)
    {
        if (WireSchema.NameProblem(name) is { } problem)
            throw new ArgumentException($"The {what} is not valid: {problem}");
    }
}
