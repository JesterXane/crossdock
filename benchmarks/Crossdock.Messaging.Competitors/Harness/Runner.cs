using System.Diagnostics;
using Crossdock.Messaging.Competitors.Products;

namespace Crossdock.Messaging.Competitors.Harness;

/// <summary>The timed end-to-end runs: saturation (closed loop, N writers), fixed offered rate (open loop), duplicate skip.</summary>
internal static class Runner
{
    public static readonly TimeSpan Deadline = TimeSpan.FromMinutes(3);

    /// <summary>Writes every id with <paramref name="writers"/> concurrent writers as fast as they go; waits for every handler body.</summary>
    public static async Task SaturationAsync(IProduct product, Recorder recorder, int writers)
    {
        var ids = recorder.Ids;
        var next = -1;
        var tasks = Enumerable.Range(0, writers).Select(_ => Task.Run(async () =>
        {
            int i;
            while ((i = Interlocked.Increment(ref next)) < ids.Length)
            {
                recorder.Started(i);
                await product.WriteAsync(ids[i]);
            }
        })).ToArray();
        await Task.WhenAll(tasks);
        await WaitAsync(product, recorder);
    }

    /// <summary>Starts write i at t0 + i / rate (open loop: a slow write does not delay the next one); waits for every handler body.</summary>
    public static async Task FixedRateAsync(IProduct product, Recorder recorder, double rate)
    {
        var ids = recorder.Ids;
        var tasks = new Task[ids.Length];
        var interval = Stopwatch.Frequency / rate;
        var pacer = new Thread(() =>
        {
            var t0 = Stopwatch.GetTimestamp();
            for (var i = 0; i < ids.Length; i++)
            {
                var due = t0 + (long)(i * interval);
                while (Stopwatch.GetTimestamp() < due)
                    Thread.Yield();
                var index = i;
                recorder.Started(index);
                tasks[index] = Task.Run(() => product.WriteAsync(ids[index]));
            }
        }) { IsBackground = true, Name = "pacer" };
        pacer.Start();
        await Task.Run(pacer.Join);
        await Task.WhenAll(tasks);
        await WaitAsync(product, recorder);
    }

    /// <summary>Delivers already-handled events again, one at a time; returns each skip's latency (ms).</summary>
    public static async Task<double[]> SkipAsync(IProduct product, Recorder recorder, int count)
    {
        var ids = recorder.Ids;
        var samples = new double[Math.Min(count, ids.Length)];
        for (var i = 0; i < samples.Length; i++)
        {
            var skipped = recorder.ExpectSkip();
            var start = Stopwatch.GetTimestamp();
            await product.RedeliverAsync(ids[i]);
            await skipped.WaitAsync(TimeSpan.FromSeconds(30));
            samples[i] = Stopwatch.GetElapsedTime(start).TotalMilliseconds;
        }

        return samples;
    }

    private static async Task WaitAsync(IProduct product, Recorder recorder)
    {
        try
        {
            await recorder.AllBodies.WaitAsync(Deadline);
        }
        catch (TimeoutException)
        {
            throw new TimeoutException($"{product.Name}: not every event reached the handler within {Deadline}.");
        }
    }

    /// <summary>Waits a little for the products' "done" points after the last body (inbox commit, ack), so they are recorded.</summary>
    public static async Task SettleAsync(Recorder recorder)
    {
        try
        {
            await recorder.AllDones.WaitAsync(TimeSpan.FromSeconds(10));
        }
        catch (TimeoutException)
        {
            // A product without a done hook never completes it; its done columns are reported as n/a.
        }
    }
}
