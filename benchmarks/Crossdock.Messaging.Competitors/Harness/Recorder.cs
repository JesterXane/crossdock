using System.Collections.Concurrent;
using System.Diagnostics;

namespace Crossdock.Messaging.Competitors.Harness;

/// <summary>
/// Timestamps (Stopwatch ticks) of each event of a run, by order id: write started, producer commit returned, handler
/// body ran, and handling done (after the product's inbox commit, where the product exposes that point). Duplicate
/// deliveries are counted, never re-timed. Ids that were not registered (the overhead benchmark) are ignored.
/// </summary>
public sealed class Recorder
{
    private ConcurrentDictionary<Guid, int> _index = new();
    private long[] _start = [];
    private long[] _committed = [];
    private long[] _body = [];
    private long[] _done = [];
    private int _bodies;
    private int _dones;
    private int _expected;
    private long _redundantBodies;
    private TaskCompletionSource _allBodies = new(TaskCreationOptions.RunContinuationsAsynchronously);
    private TaskCompletionSource _allDones = new(TaskCreationOptions.RunContinuationsAsynchronously);
    private volatile TaskCompletionSource? _skip;

    public Guid[] Ids { get; private set; } = [];

    /// <summary>Handler bodies that ran again for an id already handled (a duplicate that was not skipped).</summary>
    public long RedundantBodies => Interlocked.Read(ref _redundantBodies);

    public Task AllBodies => _allBodies.Task;

    public Task AllDones => _allDones.Task;

    public void Reset(int count)
    {
        var ids = new Guid[count];
        var index = new ConcurrentDictionary<Guid, int>();
        for (var i = 0; i < count; i++)
        {
            ids[i] = Guid.CreateVersion7();
            index[ids[i]] = i;
        }

        _start = new long[count];
        _committed = new long[count];
        _body = new long[count];
        _done = new long[count];
        _bodies = 0;
        _dones = 0;
        _expected = count;
        Interlocked.Exchange(ref _redundantBodies, 0);
        _allBodies = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        _allDones = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        Ids = ids;
        _index = index;
    }

    public void Started(int i) => _start[i] = Stopwatch.GetTimestamp();

    /// <summary>The producer's commit returned (from the commit hook, or after the write call when the hook did not fire).</summary>
    public void Committed(Guid id)
    {
        if (_index.TryGetValue(id, out var i))
            Interlocked.CompareExchange(ref _committed[i], Stopwatch.GetTimestamp(), 0);
    }

    public void Body(Guid id)
    {
        var now = Stopwatch.GetTimestamp();
        if (!_index.TryGetValue(id, out var i))
            return;
        if (Interlocked.CompareExchange(ref _body[i], now, 0) != 0)
        {
            Interlocked.Increment(ref _redundantBodies);
            return;
        }

        if (Interlocked.Increment(ref _bodies) == _expected)
            _allBodies.TrySetResult();
    }

    public void Done(Guid id)
    {
        var now = Stopwatch.GetTimestamp();
        if (_index.TryGetValue(id, out var i) && Interlocked.CompareExchange(ref _done[i], now, 0) == 0 && Interlocked.Increment(ref _dones) == _expected)
            _allDones.TrySetResult();
    }

    /// <summary>Arms the signal of the next skipped duplicate.</summary>
    public Task ExpectSkip()
    {
        var skip = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        _skip = skip;
        return skip.Task;
    }

    public void Skipped() => _skip?.TrySetResult();

    public RunTimes Snapshot() => new(Ids.Length, _start, _committed, _body, _done);
}

public sealed record RunTimes(int Count, long[] Start, long[] Committed, long[] Body, long[] Done);
