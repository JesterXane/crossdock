using System.Collections.Concurrent;
using System.Diagnostics.Metrics;
using Microsoft.Extensions.Time.Testing;

namespace Crossdock.Resilience.Tests;

/// <summary>
/// <see cref="ResilienceDependency"/> on a fake clock: what <c>ExecuteAsync</c> does with the pipeline's lines. The
/// pipeline's every rule is pinned by the shared vectors (<see cref="VectorTests"/>).
/// </summary>
public sealed class DependencyTests
{
    private sealed class Failed(uint status, Pushback? pushback = null) : Exception($"status {status}")
    {
        public uint Status { get; } = status;

        public Pushback? Pushback { get; } = pushback;
    }

    private static (uint, Pushback?) Classify(Exception e) =>
        e is Failed f ? (f.Status, f.Pushback) : (GrpcCode.Unknown, null);

    private static readonly ResiliencePolicy Retries = new()
    {
        Name = "retries",
        AttemptTimeoutMs = 500,
        Retry = new RetryStage(3, 100, 1_000, 200),
    };

    private static readonly ResiliencePolicy Breaker = new()
    {
        Name = "breaker",
        Breaker = new BreakerStage(BreakerWindow.Count(2), 2, 50, 100, 60_000, 10_000, 1),
    };

    private static readonly ResiliencePolicy OneAtATime = new()
    {
        Name = "one",
        Bulkhead = new BulkheadStage(1, 0),
    };

    /// <summary>
    /// Advances the fake clock 1 ms at a time until <paramref name="task"/> finishes (at most 60 s of fake time),
    /// letting the thread pool run the pipeline's continuations between steps. The pipeline's exact times are the
    /// vectors' to pin; these tests check lower bounds, which a slow thread pool cannot break.
    /// </summary>
    private static async Task<T> Drive<T>(FakeTimeProvider time, Task<T> task)
    {
        for (var i = 0; i < 60_000 && !task.IsCompleted; i++)
        {
            await Task.Delay(TimeSpan.FromMilliseconds(1), TimeProvider.System);
            if (!task.IsCompleted)
                time.Advance(TimeSpan.FromMilliseconds(1));
        }
        return await task;
    }

    private static async Task<Exception> DriveFailure<T>(FakeTimeProvider time, Task<T> task)
    {
        try
        {
            await Drive(time, task);
        }
        catch (Exception e)
        {
            return e;
        }
        throw new Xunit.Sdk.XunitException("the call succeeded");
    }

    [Fact]
    public async Task Unavailable_is_retried_until_it_succeeds()
    {
        var time = new FakeTimeProvider();
        var dep = new ResilienceDependency("svc", Retries, seed: 7, time);
        var tries = new List<DateTimeOffset>();
        var task = dep.ExecuteAsync(_ =>
        {
            tries.Add(time.GetUtcNow());
            return tries.Count < 3 ? Task.FromException<int>(new Failed(GrpcCode.Unavailable)) : Task.FromResult(42);
        }, Classify);
        Assert.Equal(42, await Drive(time, task));
        Assert.Equal(3, tries.Count);

        Assert.Equal(1, dep.Counts.Calls);
        Assert.Equal(2, dep.Counts.Retried);
    }

    [Fact]
    public async Task The_last_attempts_exception_is_rethrown_and_other_statuses_are_not_retried()
    {
        var time = new FakeTimeProvider();
        var dep = new ResilienceDependency("svc", Retries, seed: 7, time);
        var n = 0;
        var e = await DriveFailure(time, dep.ExecuteAsync<int>(_ => { n++; throw new Failed(GrpcCode.Unavailable); }, Classify));
        Assert.IsType<Failed>(e);
        Assert.Equal(3, n);

        n = 0;
        e = await DriveFailure(time, dep.ExecuteAsync<int>(_ => { n++; throw new Failed(GrpcCode.ResourceExhausted); }, Classify));
        Assert.Equal(GrpcCode.ResourceExhausted, ((Failed)e).Status);
        Assert.Equal(1, n);

        n = 0;
        e = await DriveFailure(time, dep.ExecuteAsync<int>(_ =>
        {
            n++;
            throw new Failed(GrpcCode.Unavailable, Pushback.DoNotRetry);
        }, Classify));
        Assert.Equal(1, n);
    }

    [Fact]
    public async Task A_pushback_sets_the_wait_exactly()
    {
        var time = new FakeTimeProvider();
        var dep = new ResilienceDependency("svc", Retries, seed: 7, time);
        var tries = new List<DateTimeOffset>();
        var task = dep.ExecuteAsync(_ =>
        {
            tries.Add(time.GetUtcNow());
            return tries.Count == 1
                ? Task.FromException<int>(new Failed(GrpcCode.Unavailable, Pushback.Wait(300)))
                : Task.FromResult(1);
        }, Classify);
        await Drive(time, task);
        Assert.True((tries[1] - tries[0]).TotalMilliseconds >= 300, $"{tries[1] - tries[0]}");
    }

    [Fact]
    public async Task The_attempt_timeout_cancels_a_slow_attempt()
    {
        var time = new FakeTimeProvider();
        var dep = new ResilienceDependency("svc", Retries, seed: 7, time);
        CancellationToken seen = default;
        var started = time.GetUtcNow();
        var e = await DriveFailure(time, dep.ExecuteAsync(async ct =>
        {
            seen = ct;
            await Task.Delay(TimeSpan.FromSeconds(30), time, ct);
            return 1;
        }, Classify));
        var ex = Assert.IsType<ResilienceException>(e);
        Assert.Equal(GrpcCode.DeadlineExceeded, ex.Status);
        Assert.True(seen.IsCancellationRequested);
        Assert.True((time.GetUtcNow() - started).TotalMilliseconds >= 500);
    }

    [Fact]
    public async Task An_open_breaker_rejects_without_an_attempt()
    {
        var time = new FakeTimeProvider();
        var dep = new ResilienceDependency("svc", Breaker, seed: 7, time);
        var n = 0;
        Task<int> Fail() => dep.ExecuteAsync<int>(_ => { n++; throw new Failed(GrpcCode.Unavailable); }, Classify);
        await DriveFailure(time, Fail());
        await DriveFailure(time, Fail());
        Assert.Equal(BreakerState.Open, dep.BreakerState);
        var e = Assert.IsType<ResilienceException>(await DriveFailure(time, Fail()));
        Assert.Equal(RejectReason.BreakerOpen, e.Reason);
        Assert.Equal(GrpcCode.Unavailable, e.Status);
        Assert.Equal(2, n);

        // Once open-wait has passed, the next attempt is the probe.
        time.Advance(TimeSpan.FromSeconds(10));
        Assert.Equal(5, await Drive(time, dep.ExecuteAsync(_ => Task.FromResult(5), Classify)));
        Assert.Equal(BreakerState.Closed, dep.BreakerState);
    }

    [Fact]
    public async Task A_full_bulkhead_fails_fast_with_resource_exhausted()
    {
        var time = new FakeTimeProvider();
        var dep = new ResilienceDependency("svc", OneAtATime, seed: 7, time);
        var gate = new TaskCompletionSource<int>(TaskCreationOptions.RunContinuationsAsynchronously);
        var first = dep.ExecuteAsync(_ => gate.Task, Classify);
        var e = Assert.IsType<ResilienceException>(await DriveFailure(time, dep.ExecuteAsync(_ => Task.FromResult(2), Classify)));
        Assert.Equal(RejectReason.BulkheadFull, e.Reason);
        Assert.Equal(GrpcCode.ResourceExhausted, e.Status);
        gate.SetResult(1);
        Assert.Equal(1, await first);
        Assert.Equal(3, await dep.ExecuteAsync(_ => Task.FromResult(3), Classify));
    }

    [Fact]
    public async Task The_deadline_and_the_callers_cancel_end_the_call()
    {
        var time = new FakeTimeProvider();
        var dep = new ResilienceDependency("svc", Retries, seed: 7, time);
        var e = await DriveFailure(time, dep.ExecuteAsync<int>(_ => throw new Failed(GrpcCode.Unavailable, Pushback.Wait(900)),
            Classify, timeLeft: TimeSpan.FromMilliseconds(400)));
        Assert.Equal(GrpcCode.Unavailable, Assert.IsType<Failed>(e).Status);

        using var cts = new CancellationTokenSource();
        var never = new TaskCompletionSource<int>();
        var task = dep.ExecuteAsync(_ => never.Task, Classify, cancellationToken: cts.Token);
        await cts.CancelAsync();
        await Assert.ThrowsAnyAsync<OperationCanceledException>(() => task);
    }

    [Fact]
    public async Task The_meter_counts_calls_retries_rejections_and_transitions_by_dependency()
    {
        var seen = new ConcurrentBag<(string Name, long Value, Dictionary<string, object?> Tags)>();
        using var listener = new MeterListener();
        listener.InstrumentPublished = (i, l) =>
        {
            if (i.Meter.Name == ResilienceMeter.Name)
                l.EnableMeasurementEvents(i);
        };
        listener.SetMeasurementEventCallback<long>((i, v, tags, _) =>
            seen.Add((i.Name, v, tags.ToArray().ToDictionary(t => t.Key, t => t.Value))));
        listener.Start();

        var time = new FakeTimeProvider();
        var dep = new ResilienceDependency("metered", Breaker, seed: 7, time);
        for (var i = 0; i < 3; i++)
            await DriveFailure(time, dep.ExecuteAsync<int>(_ => throw new Failed(GrpcCode.Unavailable), Classify));

        long Sum(string name, string? key = null, string? value = null) => seen
            .Where(m => m.Name == name && (string?)m.Tags["dependency"] == "metered"
                && (key is null || (string?)m.Tags[key] == value))
            .Sum(m => m.Value);
        Assert.Equal(3, Sum("resilience.calls"));
        Assert.Equal(1, Sum("resilience.rejected", "reason", "breaker-open"));
        Assert.Equal(1, Sum("resilience.breaker.transitions", "to", "open"));
        Assert.Equal(0, Sum("resilience.retried"));
    }
}
