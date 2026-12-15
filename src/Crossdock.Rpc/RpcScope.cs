using System.Diagnostics;

namespace Crossdock.Rpc;

/// <summary>
/// A call's deadline, on the monotonic clock (<see cref="Stopwatch"/>), so a change of the wall clock never moves it.
/// </summary>
public readonly record struct RpcDeadline
{
    private RpcDeadline(long timestamp) => Timestamp = timestamp;

    /// <summary>The <see cref="Stopwatch.GetTimestamp"/> value at which the deadline passes.</summary>
    public long Timestamp { get; }

    /// <summary>The deadline <paramref name="timeout"/> from now.</summary>
    public static RpcDeadline After(TimeSpan timeout)
    {
        var now = Stopwatch.GetTimestamp();
        var ticks = timeout <= TimeSpan.Zero ? 0 : timeout.TotalSeconds * Stopwatch.Frequency;
        return new RpcDeadline(ticks >= long.MaxValue - now ? long.MaxValue : now + (long)ticks);
    }

    /// <summary>The time left, zero once it has passed.</summary>
    public TimeSpan Remaining
    {
        get
        {
            var left = Timestamp - Stopwatch.GetTimestamp();
            return left <= 0 ? TimeSpan.Zero : Stopwatch.GetElapsedTime(0, left);
        }
    }

    /// <summary>The earlier of two deadlines.</summary>
    public static RpcDeadline Earlier(RpcDeadline a, RpcDeadline b) => a.Timestamp <= b.Timestamp ? a : b;
}

/// <summary>
/// Strict mode's count of the calls made within one call context (ARCH 8, decisions 9, 21, 24 and 25): one inbound
/// call (a handler's scope), or a scope a test opens. A method that is not <c>@batch</c>, called a second time, fails
/// with <c>FAILED_PRECONDITION</c> before it is sent.
/// </summary>
public sealed class RpcCallCounter
{
    private readonly HashSet<string> _paths = new(StringComparer.Ordinal);
    private readonly Lock _lock = new();

    /// <summary>Counts one call to <paramref name="path"/>; throws for a chatty call.</summary>
    public void Count(string path, bool batch)
    {
        lock (_lock)
        {
            if (!_paths.Add(path) && !batch)
            {
                throw new RpcException(RpcStatus.FailedPrecondition, $"chatty call: {path} called twice in one call context");
            }
        }
    }
}

/// <summary>
/// The ambient call scope (decision 49): the deadline and metadata of the calls made inside it, and in strict mode
/// (ARCH 8) its call counter. The generated client reads <see cref="Current"/> on each call. The server binding opens one
/// for each handler from the request's header fields, so the calls a handler makes inherit its deadline and trace. It
/// flows with the async context (<see cref="AsyncLocal{T}"/>), like <see cref="Activity.Current"/>.
/// </summary>
public sealed class RpcScope
{
    private static readonly AsyncLocal<RpcScope?> Ambient = new();

    private RpcScope(RpcDeadline? deadline, RpcMetadata metadata, RpcCallCounter? counter)
    {
        Deadline = deadline;
        Metadata = metadata;
        Counter = counter;
    }

    /// <summary>The scope in force, or one with no deadline and empty metadata.</summary>
    public static RpcScope Current => Ambient.Value ?? None;

    private static RpcScope None { get; } = new(null, RpcMetadata.Empty, null);

    public RpcDeadline? Deadline { get; }

    public RpcMetadata Metadata { get; }

    /// <summary>Strict mode's call counter; null when strict mode is off.</summary>
    public RpcCallCounter? Counter { get; }

    /// <summary>Whether strict mode's call counter is on.</summary>
    public bool IsStrict => Counter is not null;

    /// <summary>
    /// Opens a scope until the returned value is disposed. A deadline never extends the one already in force: the
    /// earlier of the two applies. Null metadata keeps the metadata in force; the call counter in force is kept.
    /// </summary>
    public static IDisposable Begin(RpcDeadline? deadline = null, RpcMetadata? metadata = null) =>
        Open(deadline, metadata, Current.Counter);

    /// <summary>Opens a scope whose deadline is <paramref name="timeout"/> from now.</summary>
    public static IDisposable Begin(TimeSpan timeout, RpcMetadata? metadata = null) =>
        Begin(RpcDeadline.After(timeout), metadata);

    /// <summary>
    /// Opens a scope like <see cref="Begin(RpcDeadline?, RpcMetadata?)"/> with strict mode's counter on and a fresh count
    /// (decision 25): what a strict server binding opens for each handler, the strict in-process adapter for each callee,
    /// and a test opens.
    /// </summary>
    public static IDisposable BeginStrict(RpcDeadline? deadline = null, RpcMetadata? metadata = null) =>
        Open(deadline, metadata, new RpcCallCounter());

    /// <summary>Opens a scope with the given deadline, metadata and counter (null: strict mode off).</summary>
    internal static IDisposable Open(RpcDeadline? deadline, RpcMetadata? metadata, RpcCallCounter? counter)
    {
        var outer = Ambient.Value;
        var current = Current;
        var d = (current.Deadline, deadline) switch
        {
            ({ } a, { } b) => RpcDeadline.Earlier(a, b),
            (var a, null) => a,
            (null, var b) => b,
        };
        Ambient.Value = new RpcScope(d, metadata ?? current.Metadata, counter);
        return new Restore(outer);
    }

    /// <summary>Counts a call made in this scope, when strict mode is on (<see cref="RpcCallCounter.Count"/>).</summary>
    public void CountCall(string path, bool batch) => Counter?.Count(path, batch);

    private sealed class Restore(RpcScope? outer) : IDisposable
    {
        private bool _done;

        public void Dispose()
        {
            if (!_done)
            {
                _done = true;
                Ambient.Value = outer;
            }
        }
    }
}

/// <summary>The minimum budget (wiki ARCH-RPC-Format, "Deadlines and cancellation", revision 1.1).</summary>
public static class RpcBudget
{
    /// <summary>
    /// A call whose deadline has passed, or whose time left is less than <paramref name="minBudget"/>, fails with
    /// <c>DEADLINE_EXCEEDED</c> before anything is sent. A call with no deadline always passes. Returns the time left,
    /// when there is a deadline.
    /// </summary>
    public static TimeSpan? Check(RpcDeadline? deadline, TimeSpan minBudget)
    {
        if (deadline is not { } d)
        {
            return null;
        }

        var left = d.Remaining;
        if (left <= TimeSpan.Zero)
        {
            throw new RpcException(RpcStatus.DeadlineExceeded, "the deadline passed before the call started");
        }

        if (left < minBudget)
        {
            throw new RpcException(
                RpcStatus.DeadlineExceeded,
                $"{(long)left.TotalMilliseconds} ms left, less than the minimum budget of {(long)minBudget.TotalMilliseconds} ms; the call was not sent");
        }

        return left;
    }
}
