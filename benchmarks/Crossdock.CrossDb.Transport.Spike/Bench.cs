using System.Globalization;
using System.IO.Hashing;
using System.Runtime.InteropServices;
using System.Text;

namespace Crossdock.CrossDb.Transport.Spike;

/// <summary>Where the engine and the caller run.</summary>
public enum Placement
{
    /// <summary>Engine and caller on two different physical cores.</summary>
    SeparateCores,
    /// <summary>The caller on the engine core's sibling hardware thread (candidate 4).</summary>
    SiblingThread,
}

/// <summary>The logical processors a run uses.</summary>
public sealed record Cpus(int Engine, int SeparateCaller, int SiblingCaller)
{
    public int Caller(Placement p) => p == Placement.SiblingThread ? SiblingCaller : SeparateCaller;

    /// <summary>
    /// Picks a core of the fastest efficiency class that has two hardware threads for the engine, its sibling for
    /// candidate 4, and another such core for the separate-cores caller. CPU 0 is left to the OS when another such core
    /// exists.
    /// </summary>
    public static unsafe Cpus Pick(int? engine, int? separate, int? sibling)
    {
        var n = Native.AvailableCpus();
        var infos = new CoreInfo[n];
        for (var c = 0; c < n; c++)
        {
            CoreInfo info;
            infos[c] = Native.CoreInfo(c, &info) == 0 ? info : new CoreInfo { Sibling = -1, EfficiencyClass = -1 };
        }
        var best = infos.Max(i => i.EfficiencyClass);
        var smt = Enumerable.Range(0, n).Where(c => infos[c].EfficiencyClass == best && infos[c].Sibling > c).ToList();
        if (smt.Count > 2) smt.Remove(0);
        var e = engine ?? (smt.Count > 0 ? smt[0] : 0);
        var sib = sibling ?? (infos[e].Sibling >= 0 ? infos[e].Sibling : -1);
        var sep = separate ?? smt.FirstOrDefault(c => c != e && c != sib, smt.Count > 1 ? smt[1] : (e + 2) % n);
        return new Cpus(e, sep, sib);
    }
}

/// <summary>A run shape: entries in flight and statements per entry.</summary>
public sealed record Scenario(int InFlight, int Batch)
{
    public string Key => $"{InFlight}x{Batch}";

    public uint Capacity => (uint)Math.Max(2, (int)BitOperations.RoundUpToPowerOf2((uint)(InFlight * Batch)));

    public static Scenario Parse(string s)
    {
        var parts = s.Split('x');
        return new Scenario(int.Parse(parts[0], CultureInfo.InvariantCulture), int.Parse(parts[1], CultureInfo.InvariantCulture));
    }
}

file static class BitOperations
{
    public static uint RoundUpToPowerOf2(uint v) => System.Numerics.BitOperations.RoundUpToPowerOf2(v);
}

/// <summary>One row of the comparison.</summary>
public sealed record Design(
    string Key,
    string Name,
    string Role,
    Placement Placement,
    Func<Scenario, Cpus, Settings, ITransport>? Transport = null,
    Func<Cpus, IRoundTrip>? RoundTrip = null)
{
    /// <summary>The OS rivals carry one no-op with no payload, so they run only the 1x1 shape.</summary>
    public bool Supports(Scenario s) => Transport != null || (s.InFlight == 1 && s.Batch == 1);
}

/// <summary>The command line's settings.</summary>
public sealed record Settings(
    int Runs,
    int Ops,
    int WarmupOps,
    int Seed,
    int MaxPayload,
    uint SpinNs,
    IReadOnlyList<Scenario> Scenarios,
    IReadOnlySet<string>? Only,
    string Out);

public static class Designs
{
    private static EngineConfig Engine(Cpus c, uint spin) => EngineConfig.Plain(c.Engine, spin);

    /// <summary>
    /// The kernel rivals' names depend on the OS that measured them, not the one running <c>merge</c>, which reads
    /// it from the job's <c>meta.txt</c>.
    /// </summary>
    public static string KernelName(string key, bool windows) => key switch
    {
        "kernel-roundtrip" => windows ? "IOCP post and dequeue, one thread" : "io_uring NOP, one thread",
        "kernel-handoff" => windows ? "IOCP hand-off to a waiting engine thread" : "io_uring + eventfd hand-off",
        _ => throw new ArgumentException($"not a kernel rival: {key}", nameof(key)),
    };

    public static IReadOnlyList<Design> All() =>
    [
        new("proven", "Queue drained through poll/wait exports", "proven design", Placement.SeparateCores,
            (s, c, o) => new QueueTransport(s.Capacity, Engine(c, 0), 0)),
        new("callbacks", "[UnmanagedCallersOnly] completion callbacks", "platform option", Placement.SeparateCores,
            (s, c, o) => new CallbackTransport(s.Capacity, Engine(c, 0))),
        new("rings-event", "SQ/CQ rings, event wait", "candidate 1", Placement.SeparateCores,
            (s, c, o) => new RingTransport(s.Capacity, Engine(c, 0), 0)),
        new("rings-spin", "SQ/CQ rings, adaptive spin-then-park", "candidate 2", Placement.SeparateCores,
            (s, c, o) => new RingTransport(s.Capacity, Engine(c, o.SpinNs), o.SpinNs)),
        new("inplace-event", "In-place completion, event wait", "candidate 3", Placement.SeparateCores,
            (s, c, o) => new InPlaceTransport(s.Capacity, Engine(c, 0), 0)),
        new("rings-spin-sibling", "SQ/CQ rings, spin-then-park, caller on the sibling thread", "candidate 4", Placement.SiblingThread,
            (s, c, o) => new RingTransport(s.Capacity, Engine(c, o.SpinNs), o.SpinNs)),
        new("callbacks-spin", "Completion callbacks, spin-then-park", "extra", Placement.SeparateCores,
            (s, c, o) => new CallbackTransport(s.Capacity, Engine(c, o.SpinNs), o.SpinNs)),
        new("proven-spin", "Queue exports, spin-then-park", "extra", Placement.SeparateCores,
            (s, c, o) => new QueueTransport(s.Capacity, Engine(c, o.SpinNs), o.SpinNs)),
        new("inplace-spin", "In-place completion, spin-then-park", "extra", Placement.SeparateCores,
            (s, c, o) => new InPlaceTransport(s.Capacity, Engine(c, o.SpinNs), o.SpinNs)),
        new("inplace-spin-sibling", "In-place, spin-then-park, caller on the sibling thread", "extra", Placement.SiblingThread,
            (s, c, o) => new InPlaceTransport(s.Capacity, Engine(c, o.SpinNs), o.SpinNs)),
        new("proven-sibling", "Queue exports, caller on the sibling thread", "extra", Placement.SiblingThread,
            (s, c, o) => new QueueTransport(s.Capacity, Engine(c, 0), 0)),
        new("channels", "System.Threading.Channels (managed engine)", "rival", Placement.SeparateCores,
            (s, c, o) => new ChannelsTransport((int)s.Capacity, c.Engine)),
        new("disruptor-busy", "Disruptor-net, busy spin (managed engine)", "rival", Placement.SeparateCores,
            (s, c, o) => new DisruptorTransport((int)s.Capacity, c.Engine, busySpin: true)),
        new("disruptor-yield", "Disruptor-net, yielding (managed engine)", "rival", Placement.SeparateCores,
            (s, c, o) => new DisruptorTransport((int)s.Capacity, c.Engine, busySpin: false)),
        new("kernel-roundtrip", KernelName("kernel-roundtrip", OperatingSystem.IsWindows()),
            "rival", Placement.SeparateCores, RoundTrip: c => new KernelRoundTrip()),
        new("kernel-handoff", KernelName("kernel-handoff", OperatingSystem.IsWindows()),
            "rival", Placement.SeparateCores, RoundTrip: c => new KernelHandoff(c.Engine)),
    ];
}

/// <summary>Seeded payloads and their expected results.</summary>
public sealed class Workload
{
    public const int Patterns = 1024;
    public readonly byte[][] Data;
    public readonly uint[][] Lens;
    public readonly ulong[][] Expected;

    public Workload(int batch, int maxPayload, int seed)
    {
        // System.Random with a seed is deterministic for a given .NET version (its documentation); the seed and the
        // runtime version are in the report.
        var rng = new Random(seed ^ batch);
        Data = new byte[Patterns][];
        Lens = new uint[Patterns][];
        Expected = new ulong[Patterns][];
        for (var p = 0; p < Patterns; p++)
        {
            var lens = new uint[batch];
            for (var i = 0; i < batch; i++) lens[i] = (uint)rng.Next(maxPayload + 1);
            var data = new byte[lens.Sum(l => (int)l)];
            rng.NextBytes(data);
            var expected = new ulong[batch];
            var at = 0;
            for (var i = 0; i < batch; i++)
            {
                expected[i] = XxHash3.HashToUInt64(data.AsSpan(at, (int)lens[i]));
                at += (int)lens[i];
            }
            Data[p] = data;
            Lens[p] = lens;
            Expected[p] = expected;
        }
    }

    /// <summary>
    /// A differential check: .NET's <see cref="XxHash3"/> and the engine's <c>xxh3_64</c> (through
    /// <c>spike_checksum</c>) agree on every payload, so a result check compares like with like.
    /// </summary>
    public unsafe void CheckAgainstEngine()
    {
        for (var p = 0; p < Patterns; p++)
        {
            var at = 0;
            for (var i = 0; i < Lens[p].Length; i++)
            {
                var len = (int)Lens[p][i];
                fixed (byte* d = Data[p].AsSpan(at, len))
                {
                    if (Native.Checksum(d, (uint)len) != Expected[p][i])
                        throw new InvalidOperationException($"xxh3 differs between .NET and the engine (pattern {p}, statement {i})");
                }
                at += len;
            }
        }
    }
}

/// <summary>Runs one design once and records a latency per entry, in counter ticks.</summary>
public sealed class Runner(int maxOps)
{
    private readonly long[] _stamp = new long[maxOps];
    private readonly int[] _remaining = new int[maxOps];
    private readonly long[] _latency = new long[maxOps];
    private readonly Cqe[] _out = new Cqe[8192];

    public long[] Latency => _latency;

    /// <summary>Returns the number of latencies recorded and the elapsed ticks.</summary>
    public (int Count, long Elapsed) Run(ITransport t, Scenario s, Workload w, int ops)
    {
        var submitted = 0;
        var completed = 0;
        var inFlight = 0;
        var start = (long)Native.Ticks();
        while (completed < ops)
        {
            while (submitted < ops && inFlight < s.InFlight)
            {
                var p = submitted % Workload.Patterns;
                _stamp[submitted] = (long)Native.Ticks();
                if (!t.Submit((ulong)submitted + 1, w.Data[p], w.Lens[p])) break;
                _remaining[submitted] = s.Batch;
                submitted++;
                inFlight++;
            }
            var n = t.Wait(_out);
            var now = (long)Native.Ticks();
            for (var i = 0; i < n; i++)
            {
                ref var c = ref _out[i];
                var idx = (int)(c.Tag - 1);
                if ((uint)idx >= (uint)submitted || c.Index >= (uint)s.Batch)
                    throw new InvalidOperationException($"a completion for an unknown statement (tag {c.Tag}, index {c.Index})");
                if (c.Result != w.Expected[idx % Workload.Patterns][c.Index])
                    throw new InvalidOperationException($"wrong result for tag {c.Tag}, statement {c.Index}");
                var left = --_remaining[idx];
                if (left < 0) throw new InvalidOperationException($"tag {c.Tag} completed too many times");
                if (left == 0)
                {
                    _latency[completed++] = now - _stamp[idx];
                    inFlight--;
                }
            }
        }
        return (completed, (long)Native.Ticks() - start);
    }

    public (int Count, long Elapsed) Run(IRoundTrip t, int ops)
    {
        var start = (long)Native.Ticks();
        for (var i = 0; i < ops; i++)
        {
            var a = (long)Native.Ticks();
            t.Once();
            _latency[i] = (long)Native.Ticks() - a;
        }
        return (ops, (long)Native.Ticks() - start);
    }
}

/// <summary>A measured row.</summary>
public sealed record Row(Design Design, Scenario Scenario, List<RunStats> Runs)
{
    public Interval P99 { get; set; }
    public Interval P50 { get; set; }
    public double P999 => Median(Runs.Select(r => r.P999));
    public double Throughput => Median(Runs.Select(r => r.StatementsPerSecond));

    public static double Median(IEnumerable<double> values)
    {
        var a = values.Order().ToArray();
        return a.Length % 2 == 1 ? a[a.Length / 2] : (a[a.Length / 2 - 1] + a[a.Length / 2]) / 2;
    }
}

public static class Bench
{
    /// <summary>
    /// Runs every design and shape <c>Runs</c> times, interleaved: each round runs every (shape, design) pair once in
    /// a seeded shuffled order, so drift in the machine (temperature, background load) spreads across all designs.
    /// </summary>
    public static List<Row> Measure(Settings o, Cpus cpus, double nsPerTick, Action<string>? progress, Action<Row, int>? roundDone)
    {
        var designs = Designs.All().Where(d => o.Only == null || o.Only.Contains(d.Key)).ToList();
        var rows = new Dictionary<(string, string), Row>();
        var workloads = o.Scenarios.Select(s => s.Batch).Distinct().ToDictionary(b => b, b => new Workload(b, o.MaxPayload, o.Seed));
        foreach (var w in workloads.Values) w.CheckAgainstEngine();
        var runner = new Runner(Math.Max(o.Ops, o.WarmupOps));
        var pairs = o.Scenarios.SelectMany(s => designs.Where(d => d.Supports(s)).Select(d => (s, d))).ToList();
        var skipped = new HashSet<string>();
        for (var round = 0; round < o.Runs; round++)
        {
            var order = pairs.ToArray();
            new Random(o.Seed + round).Shuffle(order);
            foreach (var (s, d) in order)
            {
                if (skipped.Contains(d.Key)) continue;
                var callerCpu = cpus.Caller(d.Placement);
                if (callerCpu < 0)
                {
                    progress?.Invoke($"skip {d.Key}: no sibling hardware thread");
                    skipped.Add(d.Key);
                    continue;
                }
                if (Native.PinCurrentThread(callerCpu) != 0) throw new InvalidOperationException($"pinning the caller to {callerCpu} failed");
                var w = workloads[s.Batch];
                (int Count, long Elapsed) r;
                if (d.Transport != null)
                {
                    using var t = d.Transport(s, cpus, o);
                    runner.Run(t, s, w, o.WarmupOps);
                    r = runner.Run(t, s, w, o.Ops);
                }
                else
                {
                    using var t = d.RoundTrip!(cpus);
                    if (t is KernelRoundTrip { Available: false } or KernelHandoff { Available: false })
                    {
                        progress?.Invoke($"skip {d.Key}: the OS refused it");
                        skipped.Add(d.Key);
                        continue;
                    }
                    runner.Run(t, o.WarmupOps);
                    r = runner.Run(t, o.Ops);
                }
                var stats = Stats.Summarize(runner.Latency, r.Count, nsPerTick, r.Elapsed * nsPerTick, (long)r.Count * (d.Transport != null ? s.Batch : 1));
                if (!rows.TryGetValue((d.Key, s.Key), out var row)) rows[(d.Key, s.Key)] = row = new Row(d, s, []);
                row.Runs.Add(stats);
                progress?.Invoke($"round {round + 1}/{o.Runs} {s.Key,-5} {d.Key,-22} p50 {stats.P50,8:F0} ns  p99 {stats.P99,8:F0} ns");
                roundDone?.Invoke(row, round);
            }
        }
        var list = rows.Values.OrderBy(r => o.Scenarios.ToList().IndexOf(r.Scenario)).ThenBy(r => designs.IndexOf(r.Design)).ToList();
        foreach (var row in list)
        {
            row.P99 = Stats.BootstrapMedian(row.Runs.Select(x => x.P99).ToList(), 10_000, o.Seed);
            row.P50 = Stats.BootstrapMedian(row.Runs.Select(x => x.P50).ToList(), 10_000, o.Seed);
        }
        return list;
    }

    public static string Report(Settings o, Cpus cpus, double nsPerTick, (double Counter, double Stopwatch) stampCost,
        (double Separate, double Sibling) pingPong, IReadOnlyList<Row> rows)
    {
        var sb = new StringBuilder();
        var inv = CultureInfo.InvariantCulture;
        sb.AppendLine("# JAM-951 transport spike: results").AppendLine();
        sb.AppendLine($"- Machine: {MachineName()}, {Environment.ProcessorCount} logical processors, {RuntimeInformation.OSDescription}");
        sb.AppendLine($"- Runtime: .NET {Environment.Version}, {RuntimeInformation.ProcessArchitecture}");
        sb.AppendLine(string.Create(inv, $"- Engine CPU {cpus.Engine}, separate-core caller CPU {cpus.SeparateCaller}, sibling caller CPU {cpus.SiblingCaller}"));
        sb.AppendLine(string.Create(inv, $"- Runs {o.Runs} x {o.Ops:N0} entries (warm-up {o.WarmupOps:N0}), seed {o.Seed}, payloads 0-{o.MaxPayload} bytes, spin cap {o.SpinNs} ns"));
        sb.AppendLine(string.Create(inv, $"- Stamp: CPU counter, {1 / nsPerTick:F3} ticks/ns (calibrated against Stopwatch), invariant: {Native.TicksInvariant() == 1}; one stamp costs {stampCost.Counter:F1} ns (Stopwatch: {(stampCost.Stopwatch > 0 ? stampCost.Stopwatch.ToString("F1", inv) + " ns" : "below its resolution")}, resolution {1e9 / System.Diagnostics.Stopwatch.Frequency:F0} ns)"));
        sb.AppendLine(string.Create(inv, $"- Hardware limit (cache-line ping-pong, round trip = 2 x one-way): separate cores {2 * pingPong.Separate:F1} ns, sibling threads {(pingPong.Sibling > 0 ? (2 * pingPong.Sibling).ToString("F1", inv) + " ns" : "n/a")}"));
        sb.AppendLine("- Latency is per entry, from just before submit to the reap that delivered its last statement; each figure is the median across runs, with a percentile-bootstrap 99% interval (10,000 resamples).").AppendLine();
        foreach (var group in rows.GroupBy(r => r.Scenario)) Table(sb, group.Key, group.ToList());
        return sb.ToString();
    }

    /// <summary>One shape's table: every design's p50, p99 with its interval, p99.9, throughput and the verdict.</summary>
    public static void Table(StringBuilder sb, Scenario s, IReadOnlyList<Row> group)
    {
        var inv = CultureInfo.InvariantCulture;
        sb.AppendLine($"## {s.InFlight} in flight, {s.Batch} statement(s) per entry").AppendLine();
        sb.AppendLine("| Design | Role | p50 ns | p99 ns [99% CI] | p99.9 ns | statements/s | vs proven (p99) |");
        sb.AppendLine("| -- | -- | --: | --: | --: | --: | -- |");
        var proven = group.FirstOrDefault(r => r.Design.Key == "proven");
        foreach (var r in group)
        {
            var verdict = "";
            if (proven != null && r != proven)
            {
                var (wins, imp) = Stats.Decide(proven.P99, r.P99);
                verdict = string.Create(inv, $"{imp * 100:+0.0;-0.0}%{(wins ? ", meets rule 18" : "")}");
            }
            sb.AppendLine(string.Create(inv,
                $"| {r.Design.Name} | {r.Design.Role} | {r.P50.Point:F0} | {r.P99.Point:F0} [{r.P99.Low:F0}, {r.P99.High:F0}] | {r.P999:F0} | {r.Throughput:N0} | {verdict} |"));
        }
        sb.AppendLine();
    }

    /// <summary>
    /// The facts about one job's machine and settings, as <c>key=value</c> lines, for <c>merge</c>.
    /// </summary>
    public static void WriteMeta(string path, string label, Settings o, Cpus cpus, double nsPerTick,
        (double Counter, double Stopwatch) stampCost, (double Separate, double Sibling) pingPong)
    {
        var inv = CultureInfo.InvariantCulture;
        var lines = new[]
        {
            $"label={label}",
            $"cpu={MachineName()}",
            string.Create(inv, $"logical={Environment.ProcessorCount}"),
            $"os={RuntimeInformation.OSDescription}",
            $"runtime=.NET {Environment.Version}, {RuntimeInformation.ProcessArchitecture}",
            string.Create(inv, $"cpus=engine {cpus.Engine}, separate-core caller {cpus.SeparateCaller}, sibling caller {cpus.SiblingCaller}"),
            string.Create(inv, $"settings={o.Runs} runs x {o.Ops:N0} entries (warm-up {o.WarmupOps:N0}), seed {o.Seed}, payloads 0-{o.MaxPayload} bytes, spin cap {o.SpinNs} ns"),
            string.Create(inv, $"counter={1 / nsPerTick:F3} ticks/ns, invariant {Native.TicksInvariant() == 1}, one stamp {stampCost.Counter:F1} ns"),
            string.Create(inv, $"limit=separate cores {2 * pingPong.Separate:F1} ns, sibling threads {(pingPong.Sibling > 0 ? (2 * pingPong.Sibling).ToString("F1", inv) + " ns" : "n/a")}"),
            $"commit={Environment.GetEnvironmentVariable("GITHUB_SHA") ?? "local"}",
            $"run={(Environment.GetEnvironmentVariable("GITHUB_RUN_ID") is { } id ? $"{Environment.GetEnvironmentVariable("GITHUB_SERVER_URL")}/{Environment.GetEnvironmentVariable("GITHUB_REPOSITORY")}/actions/runs/{id}" : "local")}",
        };
        File.WriteAllLines(path, lines);
    }

    /// <summary>
    /// Combines the jobs of a workflow run: every directory under <paramref name="input"/> holding <c>runs.csv</c> and
    /// <c>meta.txt</c>. Writes one report per label (one per OS leg), with each shape's machine facts above its table,
    /// because each shape ran on its own runner.
    /// </summary>
    public static IReadOnlyList<string> Merge(string input, string output, int seed)
    {
        var inv = CultureInfo.InvariantCulture;
        var designs = Designs.All().ToDictionary(d => d.Key);
        var order = Designs.All().Select(d => d.Key).ToList();
        var jobs = Directory.GetFiles(input, "runs.csv", SearchOption.AllDirectories)
            .Select(csv =>
            {
                var meta = File.ReadAllLines(Path.Combine(Path.GetDirectoryName(csv)!, "meta.txt"))
                    .Select(l => l.Split('=', 2)).Where(p => p.Length == 2).ToDictionary(p => p[0], p => p[1]);
                var windows = meta.GetValueOrDefault("os", "").Contains("Windows", StringComparison.Ordinal);
                var rows = new Dictionary<(string, string), Row>();
                foreach (var line in File.ReadLines(csv).Skip(1))
                {
                    var f = line.Split(',');
                    var s = Scenario.Parse(f[1]);
                    var design = f[0].StartsWith("kernel-", StringComparison.Ordinal)
                        ? designs[f[0]] with { Name = Designs.KernelName(f[0], windows) }
                        : designs[f[0]];
                    if (!rows.TryGetValue((f[0], f[1]), out var row)) rows[(f[0], f[1])] = row = new Row(design, s, []);
                    double D(int i) => double.Parse(f[i], inv);
                    row.Runs.Add(new RunStats(D(3), D(4), D(5), D(6), D(7), D(8)));
                }
                foreach (var row in rows.Values)
                {
                    row.P99 = Stats.BootstrapMedian(row.Runs.Select(x => x.P99).ToList(), 10_000, seed);
                    row.P50 = Stats.BootstrapMedian(row.Runs.Select(x => x.P50).ToList(), 10_000, seed);
                }
                return (Meta: meta, Rows: rows.Values.OrderBy(r => order.IndexOf(r.Design.Key)).ToList());
            })
            .ToList();
        Directory.CreateDirectory(output);
        var written = new List<string>();
        var shapes = new[] { "1x1", "64x1", "1x8", "1x64", "64x8", "64x64" };
        foreach (var leg in jobs.GroupBy(j => j.Meta.GetValueOrDefault("label", "unknown")))
        {
            var sb = new StringBuilder();
            var first = leg.First().Meta;
            sb.AppendLine($"# JAM-951 transport spike: {leg.Key}").AppendLine();
            sb.AppendLine($"- Workflow run: {first.GetValueOrDefault("run")} (commit `{first.GetValueOrDefault("commit")}`)");
            sb.AppendLine($"- Runtime: {first.GetValueOrDefault("runtime")}; settings: {first.GetValueOrDefault("settings")}");
            sb.AppendLine("- Each shape ran as its own job, on its own runner; its machine facts are above its table. Latency is per entry, from just before submit to the reap that delivered its last statement; each figure is the median across runs, with a percentile-bootstrap 99% interval (10,000 resamples).").AppendLine();
            var tables = leg.SelectMany(j => j.Rows.GroupBy(r => r.Scenario).Select(g => (j.Meta, Scenario: g.Key, Rows: g.ToList())))
                .OrderBy(t => Array.IndexOf(shapes, t.Scenario.Key));
            foreach (var (m, s, group) in tables)
            {
                var table = new StringBuilder();
                Table(table, s, group);
                var text = table.ToString();
                var cut = text.IndexOf('\n') + 1;
                sb.Append(text[..cut]).AppendLine();
                sb.AppendLine($"- Runner: {m.GetValueOrDefault("cpu")}, {m.GetValueOrDefault("logical")} logical processors, {m.GetValueOrDefault("os")}; {m.GetValueOrDefault("cpus")}");
                sb.AppendLine($"- Counter: {m.GetValueOrDefault("counter")}. Hardware limit (round trip = 2 x one-way ping-pong): {m.GetValueOrDefault("limit")}");
                sb.Append(text[cut..]);
            }
            var path = Path.Combine(output, $"{leg.Key}.md");
            File.WriteAllText(path, sb.ToString());
            written.Add(path);
        }
        return written;
    }

    public static void WriteCsv(string path, IReadOnlyList<Row> rows)
    {
        var inv = CultureInfo.InvariantCulture;
        var sb = new StringBuilder("design,scenario,run,p50_ns,p99_ns,p999_ns,max_ns,mean_ns,statements_per_s\n");
        foreach (var r in rows)
            for (var i = 0; i < r.Runs.Count; i++)
            {
                var x = r.Runs[i];
                sb.AppendLine(string.Create(inv, $"{r.Design.Key},{r.Scenario.Key},{i + 1},{x.P50:F1},{x.P99:F1},{x.P999:F1},{x.Max:F1},{x.Mean:F1},{x.StatementsPerSecond:F0}"));
            }
        File.WriteAllText(path, sb.ToString());
    }

    public static string MachineName()
    {
        try
        {
            if (OperatingSystem.IsWindows())
            {
                using var key = Microsoft.Win32.Registry.LocalMachine.OpenSubKey(@"HARDWARE\DESCRIPTION\System\CentralProcessor\0");
                return (key?.GetValue("ProcessorNameString") as string)?.Trim() ?? "unknown CPU";
            }
            if (OperatingSystem.IsLinux())
                return File.ReadLines("/proc/cpuinfo").FirstOrDefault(l => l.StartsWith("model name", StringComparison.Ordinal))?.Split(':', 2)[1].Trim() ?? "unknown CPU";
        }
        catch (IOException)
        {
        }
        return "unknown CPU";
    }
}
