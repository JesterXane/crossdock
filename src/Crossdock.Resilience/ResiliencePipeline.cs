namespace Crossdock.Resilience;

// The pipeline's decisions for one dependency, with no I/O (wiki ARCH-Resilience-Policy-Format, "Pipeline
// semantics"): a clock in milliseconds that the caller supplies, calls that start, attempts that end, and the lines
// the pipeline emits. A line-for-line twin of arch-resilience's pipeline.rs (decision 1); the shared vectors
// (arch/crates/arch-resilience/golden/resilience-vectors/v1/) hold both to the same lines.
//
// Every method first handles what falls due at or before its `now`, in time order (ties in the order they were
// scheduled), then its own event. What each one emits is read with Take. Statuses are gRPC code numbers
// (decision 30), so the pipeline knows no transport. Not thread-safe: PipelineRunner drives it under a lock.

/// <summary>The gRPC status codes the pipeline names (gRPC's statuscodes.md).</summary>
public static class GrpcCode
{
    public const uint Ok = 0;
    public const uint Cancelled = 1;
    public const uint Unknown = 2;
    public const uint InvalidArgument = 3;
    public const uint DeadlineExceeded = 4;
    public const uint ResourceExhausted = 8;
    public const uint FailedPrecondition = 9;
    public const uint Internal = 13;
    public const uint Unavailable = 14;
}

/// <summary>Why a call failed locally (wiki "Local rejections"), the <c>reason</c> tag of <c>resilience.rejected</c>.</summary>
public enum RejectReason
{
    BreakerOpen,
    BulkheadFull,
    BudgetExhausted,
    Deadline,
}

/// <summary>The breaker's states.</summary>
public enum BreakerState
{
    Closed,
    Open,
    HalfOpen,
}

/// <summary>A server's retry pushback (rpc/1 revision 1.2): wait this long, or do not retry.</summary>
public readonly record struct Pushback
{
    private Pushback(bool noRetry, uint waitMs) => (NoRetry, WaitMs) = (noRetry, waitMs);

    public bool NoRetry { get; }

    /// <summary>The wait, when <see cref="NoRetry"/> is false.</summary>
    public uint WaitMs { get; }

    public static Pushback Wait(uint ms) => new(false, ms);

    public static Pushback DoNotRetry { get; } = new(true, 0);
}

/// <summary>The names and statuses of reasons and states, as the wiki and the metrics spell them.</summary>
public static class ResilienceNames
{
    /// <summary>The reasons in the order of the <c>resilience.rejected</c> counters.</summary>
    public static IReadOnlyList<RejectReason> Reasons { get; } =
        [RejectReason.BreakerOpen, RejectReason.BulkheadFull, RejectReason.BudgetExhausted, RejectReason.Deadline];

    /// <summary>The states in the order of the <c>resilience.breaker.transitions</c> counters: open, half-open, closed.</summary>
    public static IReadOnlyList<BreakerState> States { get; } = [BreakerState.Open, BreakerState.HalfOpen, BreakerState.Closed];

    public static string Name(RejectReason r) => r switch
    {
        RejectReason.BreakerOpen => "breaker-open",
        RejectReason.BulkheadFull => "bulkhead-full",
        RejectReason.BudgetExhausted => "budget-exhausted",
        _ => "deadline",
    };

    /// <summary>The status the caller gets.</summary>
    public static uint Status(RejectReason r) => r switch
    {
        RejectReason.BulkheadFull => GrpcCode.ResourceExhausted,
        RejectReason.Deadline => GrpcCode.DeadlineExceeded,
        _ => GrpcCode.Unavailable,
    };

    public static string Name(BreakerState s) => s switch
    {
        BreakerState.Closed => "closed",
        BreakerState.Open => "open",
        _ => "half-open",
    };
}

/// <summary>The kinds of emitted line (wiki "Shared vectors", "Emitted lines").</summary>
public enum EmitKind
{
    Attempt,
    Queued,
    Timeout,
    Wait,
    Reject,
    Done,
    Breaker,
}

/// <summary>
/// One emitted line. <see cref="N"/> is the attempt (Attempt, Queued, Timeout), <see cref="Ms"/> the wait,
/// <see cref="Status"/> and <see cref="BudgetExhausted"/> a Done's, <see cref="State"/> a Breaker line's.
/// </summary>
public readonly record struct Emit(
    EmitKind Kind,
    ulong Call = 0,
    int N = 0,
    long Ms = 0,
    RejectReason Reason = default,
    uint Status = 0,
    bool BudgetExhausted = false,
    BreakerState State = default);

/// <summary>The counts behind the four metrics (wiki "Telemetry").</summary>
public sealed record Counts
{
    public long Calls { get; set; }

    /// <summary>By <see cref="ResilienceNames.Reasons"/>' order.</summary>
    public long[] Rejected { get; init; } = new long[4];

    public long Retried { get; set; }

    /// <summary>By <see cref="ResilienceNames.States"/>' order: open, half-open, closed.</summary>
    public long[] Transitions { get; init; } = new long[3];

    public Counts Copy() => new()
    {
        Calls = Calls,
        Rejected = (long[])Rejected.Clone(),
        Retried = Retried,
        Transitions = (long[])Transitions.Clone(),
    };
}

/// <summary>The pipeline state of one dependency (decision 24's <c>ResiliencePipeline</c>).</summary>
public sealed class ResiliencePipeline
{
    private enum TimerKind
    {
        Retry,
        QueueExpire,
        AttemptTimeout,
        Deadline,
    }

    /// <summary>A scheduled item: due time, then scheduling order.</summary>
    private readonly record struct TimerKey(long Due, long Seq, ulong Call, TimerKind Kind) : IComparable<TimerKey>
    {
        public int CompareTo(TimerKey o)
        {
            var c = Due.CompareTo(o.Due);
            if (c != 0)
                return c;
            c = Seq.CompareTo(o.Seq);
            if (c != 0)
                return c;
            c = Call.CompareTo(o.Call);
            return c != 0 ? c : Kind.CompareTo(o.Kind);
        }
    }

    private enum Phase
    {
        /// <summary>Between attempts: the backoff or pushback wait.</summary>
        Waiting,
        Queued,
        InFlight,
        /// <summary>A streaming call past its first message: outside the pipeline, holding its permit until it ends.</summary>
        Streaming,
    }

    private sealed class CallState
    {
        public long? Deadline;
        public bool Stream;
        public int Attempt;
        public Phase Phase;
        public long Started;
        public int BackoffStep;
        public long? Ticket;
        public readonly List<TimerKey> Timers = [];
    }

    private enum BKind
    {
        Closed,
        Open,
        HalfOpen,
    }

    private readonly ResiliencePolicy _policy;
    private readonly IJitterSource _rng;
    private readonly SortedDictionary<ulong, CallState> _calls = [];
    private readonly SortedSet<TimerKey> _timers = [];
    private long _seq;

    private BKind _bstate = BKind.Closed;
    private long _openSince;
    private int _hoStarted, _hoRecorded, _hoFailures, _hoSlow;
    private long _epoch;
    private readonly LinkedList<(bool Failure, bool Slow)> _outcomes = new();
    private readonly LinkedList<long[]> _breakerBuckets = new(); // second, outcomes, failures, slow

    private int _inUse;
    private readonly LinkedList<ulong> _queue = new();
    private readonly LinkedList<long[]> _budgetBuckets = new(); // second, first attempts, retries
    private readonly List<Emit> _out = [];

    /// <summary>A dependency's pipeline, its jitter generator seeded with <paramref name="seed"/> (SplitMix64, then Xoshiro256**).</summary>
    public ResiliencePipeline(ResiliencePolicy policy, ulong seed)
        : this(policy, Xoshiro256StarStar.FromSeed(seed))
    {
    }

    /// <summary>A pipeline whose jitter draws come from <paramref name="jitter"/>.</summary>
    public ResiliencePipeline(ResiliencePolicy policy, IJitterSource jitter)
    {
        _policy = policy;
        _rng = jitter;
    }

    public ResiliencePolicy Policy => _policy;

    /// <summary>The metric counts so far.</summary>
    public Counts Counts { get; } = new();

    /// <summary>The breaker's state, as of the last event.</summary>
    public BreakerState BreakerState => _bstate switch
    {
        BKind.Closed => BreakerState.Closed,
        BKind.Open => BreakerState.Open,
        _ => BreakerState.HalfOpen,
    };

    /// <summary>The emitted lines since the last <see cref="Take"/>.</summary>
    public List<Emit> Take()
    {
        var o = new List<Emit>(_out);
        _out.Clear();
        return o;
    }

    /// <summary>When the next scheduled item falls due, if any.</summary>
    public long? NextDue => _timers.Count == 0 ? null : _timers.Min.Due;

    /// <summary>When the next scheduled item of <paramref name="call"/> falls due, if any.</summary>
    public long? NextDueOf(ulong call) =>
        _calls.TryGetValue(call, out var c) && c.Timers.Count > 0 ? c.Timers.Min(t => t.Due) : null;

    /// <summary>Whether <paramref name="call"/> is still in the pipeline.</summary>
    public bool IsLive(ulong call) => _calls.ContainsKey(call);

    /// <summary>Handles what falls due at or before <paramref name="now"/>.</summary>
    public void Advance(long now)
    {
        while (_timers.Count > 0)
        {
            var key = _timers.Min;
            if (key.Due > now)
                break;
            _timers.Remove(key);
            if (_calls.TryGetValue(key.Call, out var c))
                c.Timers.Remove(key);
            switch (key.Kind)
            {
                case TimerKind.Retry:
                    TryAttempt(key.Call, key.Due);
                    break;
                case TimerKind.QueueExpire:
                    QueueExpired(key.Call);
                    break;
                case TimerKind.AttemptTimeout:
                    var n = _calls.TryGetValue(key.Call, out var cs) ? cs.Attempt : 0;
                    _out.Add(new Emit(EmitKind.Timeout, key.Call, N: n));
                    AttemptEnded(key.Call, n, GrpcCode.DeadlineExceeded, null, key.Due);
                    break;
                case TimerKind.Deadline:
                    Stop(key.Call, GrpcCode.DeadlineExceeded, key.Due);
                    break;
            }
        }
    }

    /// <summary>A call starts. <paramref name="deadline"/> is absolute, on the same clock as <paramref name="now"/>.</summary>
    public void Start(ulong call, long now, long? deadline, bool stream)
    {
        Advance(now);
        if (_calls.ContainsKey(call))
            throw new InvalidOperationException($"call {call} is already live");
        Counts.Calls++;
        if (deadline is { } d0 && d0 <= now)
        {
            Reject(call, RejectReason.Deadline);
            return;
        }
        if (_policy.Budget is not null)
            BudgetBucket(now)[1]++;
        _calls[call] = new CallState { Deadline = deadline, Stream = stream, Attempt = 1, Phase = Phase.Waiting };
        if (deadline is { } d)
            Schedule(call, d, TimerKind.Deadline);
        TryAttempt(call, now);
    }

    /// <summary>
    /// Attempt <paramref name="n"/> of <paramref name="call"/> ended with <paramref name="status"/>. An end for an
    /// attempt that is not in flight (it timed out, or the call ended) is ignored.
    /// </summary>
    public void End(ulong call, int n, uint status, Pushback? pushback, long now)
    {
        Advance(now);
        AttemptEnded(call, n, status, pushback, now);
    }

    /// <summary>Attempt <paramref name="n"/> of a streaming call received its first message: a success for the breaker, and the end of retries.</summary>
    public void Message(ulong call, int n, long now)
    {
        Advance(now);
        if (!_calls.TryGetValue(call, out var c) || c.Phase != Phase.InFlight || !c.Stream || c.Attempt != n)
            return;
        CancelTimer(call, TimerKind.AttemptTimeout);
        if (c.Ticket is { } t)
        {
            c.Ticket = null;
            Record(t, false, IsSlow(now - c.Started), now);
        }
        c.Phase = Phase.Streaming;
    }

    /// <summary>The caller cancels the call.</summary>
    public void Cancel(ulong call, long now)
    {
        Advance(now);
        Stop(call, GrpcCode.Cancelled, now);
    }

    // ---------------------------------------------------------------------------------------------------------------

    private void Schedule(ulong call, long due, TimerKind kind)
    {
        _seq++;
        var key = new TimerKey(due, _seq, call, kind);
        _timers.Add(key);
        if (_calls.TryGetValue(call, out var c))
            c.Timers.Add(key);
    }

    private void CancelTimer(ulong call, TimerKind kind)
    {
        if (!_calls.TryGetValue(call, out var c))
            return;
        foreach (var t in c.Timers.Where(t => t.Kind == kind).ToList())
        {
            _timers.Remove(t);
            c.Timers.Remove(t);
        }
    }

    private void RemoveCall(ulong call)
    {
        if (_calls.Remove(call, out var c))
        {
            foreach (var t in c.Timers)
                _timers.Remove(t);
        }
    }

    private void Reject(ulong call, RejectReason reason)
    {
        Counts.Rejected[(int)reason]++;
        _out.Add(new Emit(EmitKind.Reject, call, Reason: reason));
        RemoveCall(call);
    }

    private void Done(ulong call, uint status, bool budgetExhausted)
    {
        if (budgetExhausted)
            Counts.Rejected[(int)RejectReason.BudgetExhausted]++;
        _out.Add(new Emit(EmitKind.Done, call, Status: status, BudgetExhausted: budgetExhausted));
        RemoveCall(call);
    }

    /// <summary>Runs the call's current attempt through the breaker and the bulkhead.</summary>
    private void TryAttempt(ulong call, long now)
    {
        if (!_calls.TryGetValue(call, out var c))
            return;
        if (c.Deadline is { } d && d <= now)
        {
            Reject(call, RejectReason.Deadline);
            return;
        }
        if (Admit(now) is not { } ticket)
        {
            Reject(call, RejectReason.BreakerOpen);
            return;
        }
        c.Ticket = ticket;
        if (_policy.Bulkhead is { } b && _inUse >= b.MaxConcurrent)
        {
            if (b.MaxWaitMs == 0)
            {
                Release(ticket);
                Reject(call, RejectReason.BulkheadFull);
            }
            else
            {
                _queue.AddLast(call);
                c.Phase = Phase.Queued;
                _out.Add(new Emit(EmitKind.Queued, call, N: c.Attempt));
                Schedule(call, now + b.MaxWaitMs, TimerKind.QueueExpire);
            }
            return;
        }
        Send(call, now);
    }

    /// <summary>The attempt takes a permit and is sent.</summary>
    private void Send(ulong call, long now)
    {
        if (_policy.Bulkhead is not null)
            _inUse++;
        var c = _calls[call];
        c.Phase = Phase.InFlight;
        c.Started = now;
        if (c.Attempt > 1)
            Counts.Retried++;
        _out.Add(new Emit(EmitKind.Attempt, call, N: c.Attempt));
        if (_policy.AttemptTimeoutMs is { } t)
            Schedule(call, now + t, TimerKind.AttemptTimeout);
    }

    /// <summary>Gives a permit back and lets the first queued attempt take it.</summary>
    private void GiveBackPermit(long now)
    {
        if (_policy.Bulkhead is null)
            return;
        _inUse--;
        if (_queue.First is { } first)
        {
            _queue.RemoveFirst();
            CancelTimer(first.Value, TimerKind.QueueExpire);
            Send(first.Value, now);
        }
    }

    private void QueueExpired(ulong call)
    {
        _queue.Remove(call);
        if (_calls.TryGetValue(call, out var c) && c.Ticket is { } t)
        {
            c.Ticket = null;
            Release(t);
        }
        Reject(call, RejectReason.BulkheadFull);
    }

    private bool IsSlow(long took) => _policy.Breaker is { } b && took > b.SlowCallDurationMs;

    /// <summary>Whether a status is a dependency fault the breaker records as a failure (decision 26).</summary>
    public static bool IsFailure(uint status) => status is GrpcCode.Unavailable or GrpcCode.DeadlineExceeded
        or GrpcCode.Internal or GrpcCode.Unknown or GrpcCode.ResourceExhausted;

    private void AttemptEnded(ulong call, int n, uint status, Pushback? pushback, long now)
    {
        if (!_calls.TryGetValue(call, out var c) || c.Attempt != n)
            return;
        switch (c.Phase)
        {
            case Phase.Streaming:
                Done(call, status, false);
                GiveBackPermit(now);
                return;
            case Phase.Waiting or Phase.Queued:
                return;
        }
        CancelTimer(call, TimerKind.AttemptTimeout);
        if (c.Ticket is { } t)
        {
            c.Ticket = null;
            Record(t, IsFailure(status), IsSlow(now - c.Started), now);
        }
        DecideRetry(call, n, status, pushback, now);
        GiveBackPermit(now);
    }

    private void DecideRetry(ulong call, int n, uint status, Pushback? pushback, long now)
    {
        if (_policy.Retry is not { } retry || status != GrpcCode.Unavailable)
        {
            Done(call, status, false);
            return;
        }
        if (pushback is { NoRetry: true } || n >= retry.MaxAttempts)
        {
            Done(call, status, false);
            return;
        }
        var c = _calls[call];
        long wait;
        if (pushback is { } p)
        {
            c.BackoffStep = 0;
            wait = p.WaitMs;
        }
        else
        {
            var b = Backoff.Ms(retry, c.BackoffStep);
            c.BackoffStep++;
            wait = Backoff.FullJitter(b, _rng);
        }
        if (c.Deadline is { } d && now + wait >= d)
        {
            Done(call, status, false);
            return;
        }
        if (!TryRetry(now))
        {
            Done(call, status, true);
            return;
        }
        c.Attempt = n + 1;
        c.Phase = Phase.Waiting;
        _out.Add(new Emit(EmitKind.Wait, call, Ms: wait));
        Schedule(call, now + wait, TimerKind.Retry);
    }

    /// <summary>Ends a call that is in the pipeline (caller cancel or deadline): nothing is recorded.</summary>
    private void Stop(ulong call, uint status, long now)
    {
        if (!_calls.TryGetValue(call, out var c))
            return;
        if (c.Ticket is { } t)
        {
            c.Ticket = null;
            Release(t);
        }
        switch (c.Phase)
        {
            case Phase.Queued:
                _queue.Remove(call);
                break;
            case Phase.InFlight or Phase.Streaming:
                Done(call, status, false);
                GiveBackPermit(now);
                return;
        }
        Done(call, status, false);
    }

    // -- breaker ----------------------------------------------------------------------------------------------------

    private void Transition(BreakerState to, long now)
    {
        _epoch++;
        _outcomes.Clear();
        _breakerBuckets.Clear();
        switch (to)
        {
            case BreakerState.Closed:
                _bstate = BKind.Closed;
                break;
            case BreakerState.Open:
                _bstate = BKind.Open;
                _openSince = now;
                break;
            default:
                _bstate = BKind.HalfOpen;
                _hoStarted = _hoRecorded = _hoFailures = _hoSlow = 0;
                break;
        }
        Counts.Transitions[ResilienceNames.States.ToList().IndexOf(to)]++;
        _out.Add(new Emit(EmitKind.Breaker, State: to));
    }

    /// <summary>The breaker's admission of one attempt: its epoch, or null when it is refused.</summary>
    private long? Admit(long now)
    {
        if (_policy.Breaker is not { } b)
            return 0;
        if (_bstate == BKind.Open)
        {
            if (now < _openSince + b.OpenWaitMs)
                return null;
            Transition(BreakerState.HalfOpen, now);
        }
        if (_bstate == BKind.HalfOpen)
        {
            if (_hoStarted >= b.HalfOpenCalls)
                return null;
            _hoStarted++;
        }
        return _epoch;
    }

    /// <summary>An admitted attempt whose outcome is not recorded gives back its half-open place.</summary>
    private void Release(long epoch)
    {
        if (epoch != _epoch)
            return;
        if (_bstate == BKind.HalfOpen && _hoStarted > 0)
            _hoStarted--;
    }

    private void Record(long epoch, bool failure, bool slow, long now)
    {
        if (_policy.Breaker is not { } b || epoch != _epoch)
            return;
        bool Over(long f, long s, long n) =>
            f * 100 >= (long)b.FailureRate * n || s * 100 >= (long)b.SlowCallRate * n;
        switch (_bstate)
        {
            case BKind.Open:
                return;
            case BKind.HalfOpen:
                _hoRecorded++;
                _hoFailures += failure ? 1 : 0;
                _hoSlow += slow ? 1 : 0;
                if (_hoRecorded >= b.HalfOpenCalls)
                    Transition(Over(_hoFailures, _hoSlow, _hoRecorded) ? BreakerState.Open : BreakerState.Closed, now);
                return;
        }
        long n, fails, slows;
        if (b.Window.IsCount)
        {
            _outcomes.AddLast((failure, slow));
            while (_outcomes.Count > b.Window.Size)
                _outcomes.RemoveFirst();
            n = _outcomes.Count;
            fails = _outcomes.Count(o => o.Failure);
            slows = _outcomes.Count(o => o.Slow);
        }
        else
        {
            var second = now / 1_000;
            while (_breakerBuckets.First is { } f && f.Value[0] + b.Window.Size <= second)
                _breakerBuckets.RemoveFirst();
            if (_breakerBuckets.Last is not { } l || l.Value[0] != second)
                _breakerBuckets.AddLast(new long[] { second, 0, 0, 0 });
            var last = _breakerBuckets.Last!.Value;
            last[1]++;
            last[2] += failure ? 1 : 0;
            last[3] += slow ? 1 : 0;
            n = _breakerBuckets.Sum(x => x[1]);
            fails = _breakerBuckets.Sum(x => x[2]);
            slows = _breakerBuckets.Sum(x => x[3]);
        }
        if (n >= b.MinimumCalls && Over(fails, slows, n))
            Transition(BreakerState.Open, now);
    }

    // -- budget -----------------------------------------------------------------------------------------------------

    private long[] BudgetBucket(long now)
    {
        long window = _policy.Budget?.WindowSeconds ?? 1;
        var second = now / 1_000;
        while (_budgetBuckets.First is { } f && f.Value[0] + window <= second)
            _budgetBuckets.RemoveFirst();
        if (_budgetBuckets.Last is not { } l || l.Value[0] != second)
            _budgetBuckets.AddLast(new long[] { second, 0, 0 });
        return _budgetBuckets.Last!.Value;
    }

    private bool TryRetry(long now)
    {
        if (_policy.Budget is not { } b)
            return true;
        BudgetBucket(now);
        var first = _budgetBuckets.Sum(x => x[1]);
        var retries = _budgetBuckets.Sum(x => x[2]);
        var allowed = first * b.Percent / 100 + (long)b.MinPerSecond * b.WindowSeconds;
        if (retries >= allowed)
            return false;
        BudgetBucket(now)[2]++;
        return true;
    }
}
