namespace Crossdock.CrossDb.Transport.Spike;

/// <summary>
/// The .NET side of every protocol is checked as the Rust callers are (<c>tests/exactly_once.rs</c>): every statement
/// completes exactly once with the right result, while the engine holds entries, completes them in a seeded random
/// order and adds seeded random delays.
/// </summary>
public static class Check
{
    private const int Statements = 50_000;

    public static bool Run(Cpus cpus)
    {
        var ok = true;
        var w1 = new Workload(1, 256, 7);
        var w8 = new Workload(8, 256, 7);
        w1.CheckAgainstEngine();
        w8.CheckAgainstEngine();
        Console.WriteLine("xxh3: .NET and the engine agree on every payload");
        foreach (var seed in new ulong[] { 0xDDBA11, 0xC0FFEE })
        {
            var chaotic = new[]
            {
                EngineConfig.Plain(-1, 0),
                new EngineConfig { Cpu = -1, Hold = 8, MaxDelayNs = 2_000, Seed = seed },
                new EngineConfig { Cpu = -1, Hold = 4, MaxDelayNs = 500, MaxSpinNs = 20_000, Seed = seed ^ 0x9E3779B97F4A7C15 },
            };
            foreach (var cfg in chaotic)
            foreach (var (batch, w) in new[] { (1, w1), (8, w8) })
            {
                var s = new Scenario(64 / batch, batch);
                var transports = new (string, Func<ITransport>)[]
                {
                    ("proven", () => new QueueTransport(s.Capacity, cfg, 0)),
                    ("proven-spin", () => new QueueTransport(s.Capacity, cfg, 20_000)),
                    ("callbacks", () => new CallbackTransport(s.Capacity, cfg)),
                    ("callbacks-spin", () => new CallbackTransport(s.Capacity, cfg, 20_000)),
                    ("rings-event", () => new RingTransport(s.Capacity, cfg, 0)),
                    ("rings-spin", () => new RingTransport(s.Capacity, cfg, 20_000)),
                    ("inplace-event", () => new InPlaceTransport(s.Capacity, cfg, 0)),
                    ("inplace-spin", () => new InPlaceTransport(s.Capacity, cfg, 20_000)),
                    ("channels", () => new ChannelsTransport((int)s.Capacity, -1)),
                    ("disruptor-yield", () => new DisruptorTransport((int)s.Capacity, -1, busySpin: false)),
                    ("disruptor-busy", () => new DisruptorTransport((int)s.Capacity, -1, busySpin: true)),
                };
                foreach (var (name, make) in transports)
                {
                    using var t = make();
                    var error = ExactlyOnce(t, s, w);
                    var label = $"{name,-16} batch {batch} hold {cfg.Hold} delay {cfg.MaxDelayNs,4} ns seed {cfg.Seed:X}";
                    Console.WriteLine(error == null ? $"ok    {label}" : $"FAIL  {label}: {error}");
                    ok &= error == null;
                }
            }
        }
        using (var k = new KernelRoundTrip())
        {
            if (k.Available) for (var i = 0; i < 1000; i++) k.Once();
            Console.WriteLine(k.Available ? "ok    kernel round trip" : "skip  kernel round trip: the OS refused it");
        }
        using (var k = new KernelHandoff(cpus.Engine))
        {
            for (var i = 0; i < 1000; i++) k.Once();
            Console.WriteLine("ok    kernel hand-off");
        }
        Console.WriteLine(ok ? "all checks passed" : "CHECKS FAILED");
        return ok;
    }

    private static string? ExactlyOnce(ITransport t, Scenario s, Workload w)
    {
        var entries = Statements / s.Batch;
        var seen = new bool[entries, s.Batch];
        var outstanding = 0;
        var submitted = 0;
        var done = 0;
        var buf = new Cqe[8192];
        while (done < entries * s.Batch)
        {
            while (submitted < entries && outstanding + s.Batch <= s.InFlight * s.Batch)
            {
                var p = submitted % Workload.Patterns;
                if (!t.Submit((ulong)submitted + 1, w.Data[p], w.Lens[p])) break;
                submitted++;
                outstanding += s.Batch;
            }
            var n = t.Wait(buf);
            for (var i = 0; i < n; i++)
            {
                var c = buf[i];
                var idx = (long)c.Tag - 1;
                if (idx < 0 || idx >= submitted || c.Index >= s.Batch) return $"unknown completion (tag {c.Tag}, index {c.Index})";
                if (seen[idx, c.Index]) return $"tag {c.Tag} statement {c.Index} completed twice";
                if (c.Result != w.Expected[idx % Workload.Patterns][c.Index]) return $"wrong result for tag {c.Tag} statement {c.Index}";
                if ((c.Flags & Cqe.FlagMore) != 0 != (c.Index + 1 < s.Batch)) return $"wrong FLAG_MORE on tag {c.Tag}";
                seen[idx, c.Index] = true;
                outstanding--;
                done++;
            }
        }
        return null;
    }
}
