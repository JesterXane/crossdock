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
/// The ambient call scope (decision 49): the deadline and metadata of the calls made inside it. The generated client
/// reads <see cref="Current"/> on each call. The server binding opens one for each handler from the request's header
/// fields, so the calls a handler makes inherit its deadline and trace. It flows with the async context
/// (<see cref="AsyncLocal{T}"/>), like <see cref="Activity.Current"/>.
/// </summary>
public sealed class RpcScope
{
    private static readonly AsyncLocal<RpcScope?> Ambient = new();

    private RpcScope(RpcDeadline? deadline, RpcMetadata metadata)
    {
        Deadline = deadline;
        Metadata = metadata;
    }

    /// <summary>The scope in force, or one with no deadline and empty metadata.</summary>
    public static RpcScope Current => Ambient.Value ?? None;

    private static RpcScope None { get; } = new(null, RpcMetadata.Empty);

    public RpcDeadline? Deadline { get; }

    public RpcMetadata Metadata { get; }

    /// <summary>
    /// Opens a scope until the returned value is disposed. A deadline never extends the one already in force: the
    /// earlier of the two applies. Null metadata keeps the metadata in force.
    /// </summary>
    public static IDisposable Begin(RpcDeadline? deadline = null, RpcMetadata? metadata = null)
    {
        var outer = Ambient.Value;
        var current = Current;
        var d = (current.Deadline, deadline) switch
        {
            ({ } a, { } b) => RpcDeadline.Earlier(a, b),
            (var a, null) => a,
            (null, var b) => b,
        };
        Ambient.Value = new RpcScope(d, metadata ?? current.Metadata);
        return new Restore(outer);
    }

    /// <summary>Opens a scope whose deadline is <paramref name="timeout"/> from now.</summary>
    public static IDisposable Begin(TimeSpan timeout, RpcMetadata? metadata = null) =>
        Begin(RpcDeadline.After(timeout), metadata);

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
