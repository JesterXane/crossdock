using System.Diagnostics;
using System.Diagnostics.Metrics;

namespace Crossdock.Resilience;

/// <summary>
/// The meter <c>Crossdock.Resilience</c> (wiki ARCH-Resilience-Policy-Format, "Telemetry"; decisions 11 and 20): four
/// counters, each tagged <c>dependency</c>, the same names as Rust's.
/// </summary>
public static class ResilienceMeter
{
    public const string Name = "Crossdock.Resilience";

    internal static readonly Meter Meter = new(Name);
    internal static readonly Counter<long> Calls = Meter.CreateCounter<long>("resilience.calls");
    internal static readonly Counter<long> Rejected = Meter.CreateCounter<long>("resilience.rejected");
    internal static readonly Counter<long> Retried = Meter.CreateCounter<long>("resilience.retried");
    internal static readonly Counter<long> Transitions = Meter.CreateCounter<long>("resilience.breaker.transitions");
}

/// <summary>Thrown when the pipeline ends a call itself: a local rejection, or a status no attempt threw.</summary>
public sealed class ResilienceException(
    string dependency, uint status, RejectReason? reason, bool budgetExhausted, string message, Exception? inner = null)
    : Exception(message, inner)
{
    public string Dependency { get; } = dependency;

    /// <summary>The gRPC status code the call ended with.</summary>
    public uint Status { get; } = status;

    /// <summary>The local rejection, if the pipeline refused the call (wiki "Local rejections").</summary>
    public RejectReason? Reason { get; } = reason;

    /// <summary>Whether a retry was refused because the retry budget was exhausted.</summary>
    public bool BudgetExhausted { get; } = budgetExhausted;
}

/// <summary>
/// One dependency's pipeline on real time (decision 32): it owns the <see cref="ResiliencePipeline"/>, the lock it
/// runs under, the clock (whole milliseconds of <see cref="TimeProvider"/>'s monotonic timestamp, floored), the timers
/// and the reports to <see cref="ResilienceMeter"/>. Thread-safe.
/// </summary>
public sealed class ResilienceDependency
{
    private readonly Lock _gate = new();
    private readonly ResiliencePipeline _pipeline;
    private readonly TimeProvider _time;
    private readonly long _origin;
    private readonly Dictionary<ulong, PipelineCall> _live = [];
    private readonly Counts _reported = new();
    private readonly KeyValuePair<string, object?> _tag;
    private ulong _nextId;

    /// <summary>A dependency's pipeline, its jitter seeded from the OS, on <paramref name="time"/> (the system clock by default).</summary>
    public ResilienceDependency(string dependency, ResiliencePolicy policy, TimeProvider? time = null)
        : this(dependency, policy, Xoshiro256StarStar.FromOs(), time)
    {
    }

    /// <summary>The same, with a seeded generator: for tests and demos (wiki "Backoff and jitter").</summary>
    public ResilienceDependency(string dependency, ResiliencePolicy policy, ulong seed, TimeProvider? time = null)
        : this(dependency, policy, Xoshiro256StarStar.FromSeed(seed), time)
    {
    }

    private ResilienceDependency(string dependency, ResiliencePolicy policy, IJitterSource jitter, TimeProvider? time)
    {
        Dependency = dependency;
        _pipeline = new ResiliencePipeline(policy, jitter);
        _time = time ?? TimeProvider.System;
        _origin = _time.GetTimestamp();
        _tag = new("dependency", dependency);
    }

    public string Dependency { get; }

    public ResiliencePolicy Policy => _pipeline.Policy;

    /// <summary>The breaker's state now.</summary>
    public BreakerState BreakerState
    {
        get
        {
            lock (_gate)
            {
                Run(p => p.Advance(NowMs()));
                return _pipeline.BreakerState;
            }
        }
    }

    /// <summary>The counts behind the metrics so far.</summary>
    public Counts Counts
    {
        get
        {
            lock (_gate)
                return _pipeline.Counts.Copy();
        }
    }

    private long NowMs() => (long)Math.Floor(_time.GetElapsedTime(_origin).TotalMilliseconds);

    /// <summary>
    /// Starts a call through the pipeline. <paramref name="timeLeft"/> is its deadline from now, if it has one;
    /// <paramref name="stream"/> says whether its first received message ends the pipeline's part (wiki "Streams").
    /// </summary>
    public PipelineCall BeginCall(TimeSpan? timeLeft, bool stream)
    {
        lock (_gate)
        {
            var id = ++_nextId;
            var call = new PipelineCall(this, id);
            _live[id] = call;
            var now = NowMs();
            long? deadline = timeLeft is { } t ? now + (long)Math.Floor(Math.Max(0, t.TotalMilliseconds)) : null;
            Run(p => p.Start(id, now, deadline, stream));
            return call;
        }
    }

    /// <summary>
    /// Runs <paramref name="attempt"/> through the pipeline until it succeeds or the pipeline ends the call.
    /// <paramref name="classify"/> maps an attempt's exception to its gRPC status and pushback. When the call ends with
    /// the status of the last attempt's exception, that exception is rethrown; otherwise a
    /// <see cref="ResilienceException"/> is thrown, or <see cref="OperationCanceledException"/> when
    /// <paramref name="cancellationToken"/> cancelled it.
    /// </summary>
    public async Task<T> ExecuteAsync<T>(
        Func<CancellationToken, Task<T>> attempt,
        Func<Exception, (uint Status, Pushback? Pushback)> classify,
        TimeSpan? timeLeft = null,
        CancellationToken cancellationToken = default)
    {
        using var call = BeginCall(timeLeft, stream: false);
        using var onCancel = cancellationToken.Register(call.Cancel);
        Task<T>? running = null;
        CancellationTokenSource? attemptCts = null;
        var n = 0;
        T result = default!;
        Exception? last = null;
        uint lastStatus = GrpcCode.Ok;
        try
        {
            while (true)
            {
                while (call.TryTake(out var e))
                {
                    switch (e.Kind)
                    {
                        case EmitKind.Attempt:
                            n = e.N;
                            attemptCts?.Dispose();
                            attemptCts = CancellationTokenSource.CreateLinkedTokenSource(cancellationToken);
                            running = Run(attempt, attemptCts.Token);
                            break;
                        case EmitKind.Timeout:
                            attemptCts?.Cancel();
                            Observe(running);
                            running = null;
                            last = null;
                            lastStatus = GrpcCode.DeadlineExceeded;
                            break;
                        case EmitKind.Reject:
                            throw new ResilienceException(Dependency, ResilienceNames.Status(e.Reason), e.Reason, false,
                                $"{ResilienceNames.Name(e.Reason)}: the call to {Dependency} was not sent");
                        case EmitKind.Done:
                            if (e.Status == GrpcCode.Ok)
                                return result;
                            if (e.Status == GrpcCode.Cancelled && cancellationToken.IsCancellationRequested)
                                throw new OperationCanceledException(cancellationToken);
                            if (last is not null && e.Status == lastStatus && !e.BudgetExhausted)
                                System.Runtime.ExceptionServices.ExceptionDispatchInfo.Throw(last);
                            var why = e.BudgetExhausted ? " (retry budget exhausted)" : "";
                            throw new ResilienceException(Dependency, e.Status, null, e.BudgetExhausted,
                                $"the call to {Dependency} failed with status {e.Status}{why}", last);
                    }
                }
                var signal = call.WaitAsync();
                if (running is null)
                {
                    await signal.ConfigureAwait(false);
                    continue;
                }
                if (await Task.WhenAny(running, signal).ConfigureAwait(false) != running)
                    continue;
                var done = running;
                running = null;
                try
                {
                    result = await done.ConfigureAwait(false);
                    call.Ended(n, GrpcCode.Ok, null);
                }
                catch (Exception ex) when (!(ex is OperationCanceledException && cancellationToken.IsCancellationRequested))
                {
                    var (status, pushback) = classify(ex);
                    last = ex;
                    lastStatus = status;
                    call.Ended(n, status, pushback);
                }
                catch (OperationCanceledException)
                {
                    call.Cancel();
                }
            }
        }
        finally
        {
            if (running is not null)
            {
                attemptCts?.Cancel();
                Observe(running);
            }
            attemptCts?.Dispose();
        }

        static async Task<T> Run(Func<CancellationToken, Task<T>> f, CancellationToken ct) => await f(ct).ConfigureAwait(false);
    }

    private static void Observe(Task? t) =>
        t?.ContinueWith(static x => _ = x.Exception, CancellationToken.None, TaskContinuationOptions.OnlyOnFaulted,
            TaskScheduler.Default);

    // -- under the lock ---------------------------------------------------------------------------------------------

    /// <summary>Runs one pipeline event, routes what it emitted to the calls and reports the metrics. Under <see cref="_gate"/>.</summary>
    private void Run(Action<ResiliencePipeline> f)
    {
        Debug.Assert(_gate.IsHeldByCurrentThread);
        f(_pipeline);
        foreach (var e in _pipeline.Take())
        {
            if (e.Kind != EmitKind.Breaker && _live.TryGetValue(e.Call, out var c))
            {
                c.Inbox.Enqueue(e);
                if (e.Kind is EmitKind.Done or EmitKind.Reject)
                    _live.Remove(e.Call);
                c.Signal();
            }
        }
        Report();
    }

    private void Report()
    {
        var now = _pipeline.Counts;
        Add(ResilienceMeter.Calls, now.Calls - _reported.Calls);
        Add(ResilienceMeter.Retried, now.Retried - _reported.Retried);
        for (var i = 0; i < 4; i++)
            Add(ResilienceMeter.Rejected, now.Rejected[i] - _reported.Rejected[i],
                new("reason", ResilienceNames.Name(ResilienceNames.Reasons[i])));
        for (var i = 0; i < 3; i++)
            Add(ResilienceMeter.Transitions, now.Transitions[i] - _reported.Transitions[i],
                new("to", ResilienceNames.Name(ResilienceNames.States[i])));
        _reported.Calls = now.Calls;
        _reported.Retried = now.Retried;
        now.Rejected.CopyTo(_reported.Rejected, 0);
        now.Transitions.CopyTo(_reported.Transitions, 0);
    }

    private void Add(Counter<long> c, long d)
    {
        if (d > 0)
            c.Add(d, _tag);
    }

    private void Add(Counter<long> c, long d, KeyValuePair<string, object?> tag)
    {
        if (d > 0)
            c.Add(d, _tag, tag);
    }

    /// <summary>One call through a dependency's pipeline, for a caller that drives its own attempts.</summary>
    public sealed class PipelineCall : IDisposable
    {
        private readonly ResilienceDependency _dep;
        private readonly ulong _id;
        private TaskCompletionSource _signal = NewSignal();
        private bool _finished;

        internal PipelineCall(ResilienceDependency dep, ulong id) => (_dep, _id) = (dep, id);

        internal Queue<Emit> Inbox { get; } = new();

        private static TaskCompletionSource NewSignal() => new(TaskCreationOptions.RunContinuationsAsynchronously);

        /// <summary>Wakes this call's waiter. Under the dependency's lock.</summary>
        internal void Signal() => _signal.TrySetResult();

        /// <summary>
        /// The next line for this call: <see cref="EmitKind.Attempt"/> (open attempt N), <see cref="EmitKind.Timeout"/>
        /// (drop attempt N), or <see cref="EmitKind.Reject"/> and <see cref="EmitKind.Done"/>, which end the call. Other
        /// lines are skipped.
        /// </summary>
        public bool TryTake(out Emit e)
        {
            lock (_dep._gate)
            {
                while (Inbox.TryDequeue(out e))
                {
                    if (e.Kind is EmitKind.Attempt or EmitKind.Timeout)
                        return true;
                    if (e.Kind is EmitKind.Reject or EmitKind.Done)
                    {
                        _finished = true;
                        return true;
                    }
                }
                return false;
            }
        }

        /// <summary>
        /// Completes when this call may have a line to take: one was routed to it, or its next scheduled item fell due
        /// (which this then handles). Abandoning the task is harmless.
        /// </summary>
        public Task WaitAsync()
        {
            Task signal;
            long? dueIn;
            lock (_dep._gate)
            {
                if (Inbox.Count > 0)
                    return Task.CompletedTask;
                if (_signal.Task.IsCompleted)
                    _signal = NewSignal();
                signal = _signal.Task;
                var due = _dep._pipeline.NextDueOf(_id);
                dueIn = due is { } d ? Math.Max(0, d - _dep.NowMs()) : null;
            }
            if (dueIn is not { } ms)
                return signal;
            return Task.WhenAny(signal, TimerAsync(ms));
        }

        private async Task TimerAsync(long ms)
        {
            // One millisecond past the due time, so the floored clock has reached it.
            await Task.Delay(TimeSpan.FromMilliseconds(ms + 1), _dep._time).ConfigureAwait(false);
            lock (_dep._gate)
                _dep.Run(p => p.Advance(_dep.NowMs()));
        }

        /// <summary>Attempt <paramref name="n"/> ended with <paramref name="status"/> (a gRPC code) and the server's pushback.</summary>
        public void Ended(int n, uint status, Pushback? pushback)
        {
            lock (_dep._gate)
                _dep.Run(p => p.End(_id, n, status, pushback, _dep.NowMs()));
        }

        /// <summary>Attempt <paramref name="n"/> of a streaming call received its first message.</summary>
        public void FirstMessage(int n)
        {
            lock (_dep._gate)
                _dep.Run(p => p.Message(_id, n, _dep.NowMs()));
        }

        /// <summary>The caller cancels the call; it ends with CANCELLED.</summary>
        public void Cancel()
        {
            lock (_dep._gate)
                _dep.Run(p => p.Cancel(_id, _dep.NowMs()));
        }

        /// <summary>A call dropped before it ended is cancelled.</summary>
        public void Dispose()
        {
            lock (_dep._gate)
            {
                if (_finished || !_dep._pipeline.IsLive(_id))
                {
                    _dep._live.Remove(_id);
                    return;
                }
                _dep.Run(p => p.Cancel(_id, _dep.NowMs()));
                _dep._live.Remove(_id);
                _finished = true;
            }
        }
    }
}
