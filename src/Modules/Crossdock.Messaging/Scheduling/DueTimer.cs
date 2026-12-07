namespace Crossdock.Messaging.Scheduling;

/// <summary>
/// One timer on the broker's <see cref="TimeProvider"/> that wakes the scheduled-message release at the earliest due time
/// (MSG 7): a message due at tick 100 is released when the clock reaches tick 100, not on some later poll. The owner arms
/// it with each new due time; only an earlier time moves it. When it fires it is disarmed first, then the callback runs,
/// and the callback arms it again for the next due time. Thread-safe.
/// </summary>
internal sealed class DueTimer : IDisposable
{
    private readonly Lock _lock = new();
    private readonly TimeProvider _time;
    private readonly ITimer _timer;
    private long _armedMs = long.MaxValue;
    private bool _disposed;

    public DueTimer(TimeProvider time, Action onDue)
    {
        ArgumentNullException.ThrowIfNull(time);
        ArgumentNullException.ThrowIfNull(onDue);
        _time = time;
        _timer = time.CreateTimer(_ => Fire(onDue), null, Timeout.InfiniteTimeSpan, Timeout.InfiniteTimeSpan);
    }

    /// <summary>The due time the timer is armed for (Unix ms); null when it is not armed.</summary>
    public long? ArmedMs
    {
        get
        {
            lock (_lock)
                return _armedMs == long.MaxValue ? null : _armedMs;
        }
    }

    /// <summary>Arms the timer for <paramref name="dueMs"/> unless it is already armed for that time or earlier.</summary>
    public void ArmAt(long dueMs)
    {
        lock (_lock)
        {
            if (_disposed || dueMs >= _armedMs)
                return;
            _armedMs = dueMs;
            var delay = Math.Max(0, dueMs - _time.GetUtcNow().ToUnixTimeMilliseconds());
            _timer.Change(TimeSpan.FromMilliseconds(delay), Timeout.InfiniteTimeSpan);
        }
    }

    /// <summary>Disarms the timer (nothing is pending).</summary>
    public void Disarm()
    {
        lock (_lock)
        {
            if (_disposed)
                return;
            _armedMs = long.MaxValue;
            _timer.Change(Timeout.InfiniteTimeSpan, Timeout.InfiniteTimeSpan);
        }
    }

    private void Fire(Action onDue)
    {
        lock (_lock)
        {
            if (_disposed)
                return;
            _armedMs = long.MaxValue;
        }

        onDue();
    }

    public void Dispose()
    {
        lock (_lock)
        {
            if (_disposed)
                return;
            _disposed = true;
        }

        _timer.Dispose();
    }
}
