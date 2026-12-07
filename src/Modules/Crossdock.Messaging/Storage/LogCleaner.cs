using System.Collections.Concurrent;

namespace Crossdock.Messaging.Storage;

/// <summary>
/// The background cleaner: on every tick it applies retention to each registered log whose policy deletes, and runs a
/// compaction pass on each whose policy compacts (the pass itself checks the dirty ratio). It never touches an active
/// segment, so appends are not blocked. A failure on one log does not stop the others.
/// </summary>
/// <remarks>
/// The cleaner owns one <see cref="OffsetMap"/>, allocated once and reused for every log: that buffer is the broker's whole
/// compaction memory budget (Messaging:Cleaner:OffsetMapBytes). Logs are cleaned one at a time.
/// </remarks>
internal sealed class LogCleaner : IAsyncDisposable
{
    /// <summary>The default compaction memory budget: 128 MiB, Kafka's log.cleaner.dedupe.buffer.size.</summary>
    public const long DefaultOffsetMapBytes = 128L * 1024 * 1024;

    private readonly ConcurrentDictionary<PartitionLog, byte> _logs = new();
    private readonly Lock _passLock = new();
    private readonly OffsetMap _map;
    private readonly TimeSpan _interval;
    private readonly TimeProvider _time;
    private readonly CancellationTokenSource _stop = new();
    private Task? _loop;

    public LogCleaner(TimeSpan interval, TimeProvider time, long offsetMapBytes = DefaultOffsetMapBytes)
    {
        ArgumentOutOfRangeException.ThrowIfLessThanOrEqual(interval, TimeSpan.Zero);
        _interval = interval;
        ArgumentNullException.ThrowIfNull(time);
        _map = new OffsetMap(offsetMapBytes);
        _time = time;
    }

    /// <summary>How many passes have finished.</summary>
    public long Passes => Interlocked.Read(ref _passes);

    private long _passes;

    /// <summary>The last error per log, if any (logs are cleaned again on the next tick).</summary>
    public ConcurrentDictionary<PartitionLog, Exception> Errors { get; } = new();

    /// <summary>The compaction memory: the offset map's buffer.</summary>
    public long OffsetMapBytes => _map.MemoryBytes;

    public void Register(PartitionLog log) => _logs.TryAdd(log, 0);

    public void Unregister(PartitionLog log) => _logs.TryRemove(log, out _);

    public void Start() => _loop ??= Task.Run(() => RunAsync(_stop.Token));

    /// <summary>One pass over every registered log.</summary>
    public void RunOnce()
    {
        lock (_passLock) // the offset map serves one log at a time
            RunOnceLocked();
    }

    private void RunOnceLocked()
    {
        foreach (var log in _logs.Keys)
        {
            try
            {
                log.ApplyRetention();
                log.Compact(_map);
                Errors.TryRemove(log, out _);
            }
            catch (ObjectDisposedException)
            {
                Unregister(log);
            }
            catch (Exception e) when (e is IOException or LogCorruptionException or UnauthorizedAccessException)
            {
                Errors[log] = e;
            }
        }

        Interlocked.Increment(ref _passes);
    }

    private async Task RunAsync(CancellationToken cancellationToken)
    {
        using var timer = new PeriodicTimer(_interval, _time);
        try
        {
            while (await timer.WaitForNextTickAsync(cancellationToken))
                RunOnce();
        }
        catch (OperationCanceledException)
        {
            // stopping
        }
    }

    public async ValueTask DisposeAsync()
    {
        await _stop.CancelAsync();
        if (_loop is not null)
            await _loop;
        _stop.Dispose();
    }
}
