using Crossdock.Messaging.Scheduling;

namespace Crossdock.Messaging.RequestReply;

/// <summary>How a caller's wait for a reply ended.</summary>
internal enum ReplyWaitEnd
{
    /// <summary>Its reply arrived before the deadline.</summary>
    Replied,

    /// <summary>The deadline passed with no reply.</summary>
    TimedOut,

    /// <summary>The caller cancelled the request.</summary>
    Cancelled,

    /// <summary>The table was disposed (the app is stopping) while the caller waited.</summary>
    Stopped,
}

/// <summary>The end of a caller's wait: how it ended, the reply when there is one, and when it ended (Unix ms, broker clock).</summary>
internal readonly record struct ReplyWaitResult<TReply>(ReplyWaitEnd End, TReply? Reply, long EndedAtMs);

/// <summary>What became of a reply handed to <see cref="PendingReplies{TReply}.Complete"/>.</summary>
internal enum ReplyMatch
{
    /// <summary>It reached its waiting caller.</summary>
    Delivered,

    /// <summary>Its caller had already timed out: the reply is late and was not delivered.</summary>
    LateAfterTimeout,

    /// <summary>Its caller had already cancelled: the reply is late and was not delivered.</summary>
    LateAfterCancel,

    /// <summary>Its caller already had a reply (a retried request answered twice): not delivered again.</summary>
    Duplicate,

    /// <summary>No caller with that correlation id is waiting or remembered (never sent here, or ended longer ago than the memory keeps).</summary>
    Unmatched,
}

/// <summary>Counts of the table since it was created.</summary>
internal readonly record struct ReplyCounts(long Registered, long Replied, long TimedOut, long Cancelled, long Late, long Duplicates, long Unmatched);

/// <summary>
/// MSG 8: the callers of one requester instance waiting for replies, by correlation id. A caller registers before its request
/// is published and gets a task that ends exactly once: with its reply, at its deadline (timed out), when it is cancelled, or
/// when the table is disposed. Deadlines are on the broker's <see cref="TimeProvider"/>: one <see cref="DueTimer"/> armed at
/// the earliest deadline wakes the table when the clock reaches it, so a request with a deadline at tick 100 times out when
/// the clock reaches tick 100 (a deadline is reached at that instant, as a TTL expiry is: <see cref="TimeToLive.IsExpired"/>).
/// <para>
/// A wait that ended is remembered for <c>keepEnded</c> after it ended, so a reply that comes later is told apart: late
/// after a timeout, late after a cancel, or a duplicate of a reply already delivered. After that it is unmatched. Nothing
/// here is stored; the caller of <see cref="Complete"/> records what is not delivered. Thread-safe.
/// </para>
/// </summary>
internal sealed class PendingReplies<TReply> : IDisposable
{
    private readonly Lock _lock = new();
    private readonly TimeProvider _time;
    private readonly long _keepEndedMs;
    private readonly Dictionary<Guid, Waiter> _waiting = [];
    private readonly DueIndex<Waiter> _deadlines = new();
    private readonly Dictionary<Guid, ReplyWaitEnd> _ended = [];
    private readonly DueIndex<ReplyWaitEnd> _forget = new();
    private readonly DueTimer _timer;
    private long _registered;
    private long _replied;
    private long _timedOut;
    private long _cancelled;
    private long _late;
    private long _duplicates;
    private long _unmatched;
    private bool _disposed;

    public PendingReplies(TimeProvider time, TimeSpan keepEnded)
    {
        ArgumentNullException.ThrowIfNull(time);
        ArgumentOutOfRangeException.ThrowIfLessThan(keepEnded, TimeSpan.Zero);
        _time = time;
        _keepEndedMs = (long)Math.Ceiling(keepEnded.TotalMilliseconds);
        _timer = new DueTimer(time, OnDue);
    }

    /// <summary>How many callers are waiting.</summary>
    public int Waiting
    {
        get
        {
            lock (_lock)
                return _waiting.Count;
        }
    }

    /// <summary>How many ended waits are remembered (to tell a late reply from an unmatched one).</summary>
    public int Remembered
    {
        get
        {
            lock (_lock)
                return _ended.Count;
        }
    }

    public ReplyCounts Counts
    {
        get
        {
            lock (_lock)
                return new ReplyCounts(_registered, _replied, _timedOut, _cancelled, _late, _duplicates, _unmatched);
        }
    }

    /// <summary>
    /// Registers a caller for <paramref name="correlationId"/> with a deadline (Unix ms, broker clock). Returns null when
    /// that id is already waiting or remembered (ids are never reused). A deadline already reached ends the wait at once as
    /// timed out.
    /// </summary>
    public Task<ReplyWaitResult<TReply>>? Register(Guid correlationId, long deadlineMs)
    {
        Waiter waiter;
        bool due;
        lock (_lock)
        {
            ObjectDisposedException.ThrowIf(_disposed, this);
            if (_waiting.ContainsKey(correlationId) || _ended.ContainsKey(correlationId))
                return null;
            waiter = new Waiter(correlationId, deadlineMs);
            _waiting[correlationId] = waiter;
            _deadlines.Add(correlationId, deadlineMs, waiter);
            _registered++;
            due = deadlineMs <= NowMs();
        }

        if (due)
            OnDue();
        else
            _timer.ArmAt(deadlineMs);
        return waiter.Done.Task;
    }

    /// <summary>
    /// Hands a reply to the caller waiting for <paramref name="correlationId"/>. Only <see cref="ReplyMatch.Delivered"/>
    /// reaches a caller; every other outcome is for the caller of this method to record. A reply at or after the caller's
    /// deadline is late (<see cref="ReplyMatch.LateAfterTimeout"/>) and ends the wait as timed out, whether or not the timer
    /// has fired yet.
    /// </summary>
    public ReplyMatch Complete(Guid correlationId, TReply reply)
    {
        Waiter? waiter;
        Waiter? timedOut = null;
        ReplyMatch match;
        long now;
        lock (_lock)
        {
            now = NowMs();
            if (_waiting.TryGetValue(correlationId, out waiter) && now >= waiter.DeadlineMs)
            {
                // The deadline is exact: a reply at or after it is late, even when the timer has not fired yet (on the
                // real clock its callback runs a little after the deadline). The caller times out now, not with the reply.
                _waiting.Remove(correlationId);
                _deadlines.Remove(correlationId);
                Remember(correlationId, ReplyWaitEnd.TimedOut, now);
                _timedOut++;
                _late++;
                (timedOut, waiter) = (waiter, null);
                match = ReplyMatch.LateAfterTimeout;
            }
            else if (_waiting.Remove(correlationId, out waiter))
            {
                _deadlines.Remove(correlationId);
                Remember(correlationId, ReplyWaitEnd.Replied, now);
                _replied++;
                match = ReplyMatch.Delivered;
            }
            else
            {
                match = _ended.TryGetValue(correlationId, out var ended)
                    ? ended switch
                    {
                        ReplyWaitEnd.TimedOut => ReplyMatch.LateAfterTimeout,
                        ReplyWaitEnd.Cancelled => ReplyMatch.LateAfterCancel,
                        ReplyWaitEnd.Replied => ReplyMatch.Duplicate,
                        _ => ReplyMatch.Unmatched,
                    }
                    : ReplyMatch.Unmatched;
                switch (match)
                {
                    case ReplyMatch.LateAfterTimeout or ReplyMatch.LateAfterCancel:
                        _late++;
                        break;
                    case ReplyMatch.Duplicate:
                        _duplicates++;
                        break;
                    default:
                        _unmatched++;
                        break;
                }
            }
        }

        timedOut?.Done.TrySetResult(new ReplyWaitResult<TReply>(ReplyWaitEnd.TimedOut, default, now));
        waiter?.Done.TrySetResult(new ReplyWaitResult<TReply>(ReplyWaitEnd.Replied, reply, now));
        return match;
    }

    /// <summary>Ends a waiting caller's wait as cancelled. False when it is not waiting (it already ended, or never was).</summary>
    public bool Cancel(Guid correlationId)
    {
        Waiter? waiter;
        long now;
        lock (_lock)
        {
            if (!_waiting.Remove(correlationId, out waiter))
                return false;
            now = NowMs();
            _deadlines.Remove(correlationId);
            Remember(correlationId, ReplyWaitEnd.Cancelled, now);
            _cancelled++;
        }

        waiter.Done.TrySetResult(new ReplyWaitResult<TReply>(ReplyWaitEnd.Cancelled, default, now));
        return true;
    }

    /// <summary>
    /// Takes back a registration whose request was never sent (its publish failed): nothing is remembered or counted, and its
    /// wait ends as <see cref="ReplyWaitEnd.Stopped"/>. False when it is not waiting.
    /// </summary>
    public bool Withdraw(Guid correlationId)
    {
        Waiter? waiter;
        long now;
        lock (_lock)
        {
            if (!_waiting.Remove(correlationId, out waiter))
                return false;
            _deadlines.Remove(correlationId);
            _registered--;
            now = NowMs();
        }

        waiter.Done.TrySetResult(new ReplyWaitResult<TReply>(ReplyWaitEnd.Stopped, default, now));
        return true;
    }

    /// <summary>True when a caller is waiting for <paramref name="correlationId"/>.</summary>
    public bool IsWaiting(Guid correlationId)
    {
        lock (_lock)
            return _waiting.ContainsKey(correlationId);
    }

    /// <summary>How the wait for <paramref name="correlationId"/> ended, while it is remembered; null when it is waiting or unknown.</summary>
    public ReplyWaitEnd? EndOf(Guid correlationId)
    {
        lock (_lock)
            return _ended.TryGetValue(correlationId, out var end) ? end : null;
    }

    /// <summary>The timer's callback: ends every wait whose deadline is reached, forgets old ended waits, and arms the next time.</summary>
    private void OnDue()
    {
        List<Waiter>? timedOut = null;
        long now;
        long? next;
        lock (_lock)
        {
            if (_disposed)
                return;
            now = NowMs();
            foreach (var (id, _, waiter) in _deadlines.Due(now))
            {
                _deadlines.Remove(id);
                _waiting.Remove(id);
                Remember(id, ReplyWaitEnd.TimedOut, now);
                _timedOut++;
                (timedOut ??= []).Add(waiter);
            }

            foreach (var (id, _, _) in _forget.Due(now))
            {
                _forget.Remove(id);
                _ended.Remove(id);
            }

            next = Earliest(_deadlines.EarliestDueMs, _forget.EarliestDueMs);
        }

        if (timedOut is not null)
        {
            foreach (var waiter in timedOut)
                waiter.Done.TrySetResult(new ReplyWaitResult<TReply>(ReplyWaitEnd.TimedOut, default, now));
        }

        if (next is { } at)
            _timer.ArmAt(at);
    }

    /// <summary>Remembers how a wait ended until <c>keepEnded</c> after <paramref name="now"/>. Called under the lock.</summary>
    private void Remember(Guid id, ReplyWaitEnd end, long now)
    {
        if (_keepEndedMs == 0)
            return;
        var forgetAt = _keepEndedMs > long.MaxValue - now ? long.MaxValue : now + _keepEndedMs;
        _ended[id] = end;
        _forget.Remove(id);
        _forget.Add(id, forgetAt, end);
        _timer.ArmAt(forgetAt);
    }

    private static long? Earliest(long? a, long? b) => (a, b) switch
    {
        ({ } x, { } y) => Math.Min(x, y),
        ({ } x, null) => x,
        (null, { } y) => y,
        _ => null,
    };

    private long NowMs() => _time.GetUtcNow().ToUnixTimeMilliseconds();

    /// <summary>Ends every waiting caller's wait as stopped and stops the timer.</summary>
    public void Dispose()
    {
        List<Waiter> stopped;
        long now;
        lock (_lock)
        {
            if (_disposed)
                return;
            _disposed = true;
            now = NowMs();
            stopped = [.. _waiting.Values];
            _waiting.Clear();
            _ended.Clear();
        }

        _timer.Dispose();
        foreach (var waiter in stopped)
            waiter.Done.TrySetResult(new ReplyWaitResult<TReply>(ReplyWaitEnd.Stopped, default, now));
    }

    private sealed class Waiter(Guid correlationId, long deadlineMs)
    {
        public Guid CorrelationId => correlationId;

        public long DeadlineMs => deadlineMs;

        public TaskCompletionSource<ReplyWaitResult<TReply>> Done { get; } = new(TaskCreationOptions.RunContinuationsAsynchronously);
    }
}
