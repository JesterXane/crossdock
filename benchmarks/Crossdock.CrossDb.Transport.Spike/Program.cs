using System.Globalization;
using System.Runtime.CompilerServices;
using Crossdock.CrossDb.Transport.Spike;

// Spike JAM-951: the C ABI async transport, measured from .NET.
//
//   run    the measurement (rule 18): every design and shape, interleaved, then a report with 99% intervals
//   demo   a short run for the visual demo: a live line per measurement, then the table and the verdict
//   check  correctness of the .NET side of every protocol: exactly-once, right results, out-of-order completion
//   info   the machine: CPUs picked, counter rate, stamp cost, hardware limit
//   merge  combine the jobs of a GitHub Actions run (--in DIR --out DIR): one report per OS leg
//
// Options: --runs N --ops N --warmup N --seed N --max-payload N --spin-ns N --scenarios 1x1,64x1,...
//          --designs key,key --engine-cpu N --caller-cpu N --sibling-cpu N --out DIR --label NAME

var command = args.Length > 0 ? args[0] : "run";
var opt = Options.Parse(args.Skip(1).ToArray());

if (command == "merge")
{
    // No native code here: merge only reads the jobs' CSV and machine facts.
    var input = opt.Str("in") ?? throw new ArgumentException("merge needs --in DIR");
    var output = opt.Str("out") ?? throw new ArgumentException("merge needs --out DIR");
    foreach (var path in Bench.Merge(input, output, opt.Int("seed") ?? 951))
    {
        Console.WriteLine(File.ReadAllText(path));
        Console.WriteLine($"(written to {Path.GetFileName(path)})");
        Console.WriteLine();
    }
    return 0;
}

// The native library is first touched through a non-inlined function. Called inline here, the JIT bound the
// `SuppressGCTransition` import while compiling this top-level method, so `merge` failed with DllNotFoundException
// on a machine without the library (workflow run 48431126754, reproduced on Linux).
if (AbiVersion() != 1) throw new InvalidOperationException("crossdb_ffi_spike: unexpected ABI version");
var cpus = Cpus.Pick(opt.Int("engine-cpu"), opt.Int("caller-cpu"), opt.Int("sibling-cpu"));
var nsPerTick = Stats.CalibrateNsPerTick(TimeSpan.FromMilliseconds(500));

switch (command)
{
    case "info":
        Info();
        break;
    case "check":
        return Check.Run(cpus) ? 0 : 1;
    case "demo":
        Demo();
        break;
    case "run":
        Run();
        break;
    default:
        Console.Error.WriteLine($"unknown command '{command}' (run, demo, check, info, merge)");
        return 2;
}
return 0;

[MethodImpl(MethodImplOptions.NoInlining)]
static uint AbiVersion() => Native.AbiVersion();

void Info()
{
    var cost = Stats.StampCost(nsPerTick);
    Console.WriteLine($"CPU: {Bench.MachineName()}");
    Console.WriteLine($"engine CPU {cpus.Engine}, separate caller {cpus.SeparateCaller}, sibling caller {cpus.SiblingCaller}");
    Console.WriteLine(string.Create(CultureInfo.InvariantCulture, $"counter: {1 / nsPerTick:F3} ticks/ns, invariant {Native.TicksInvariant() == 1}, stamp {cost.CounterNs:F1} ns, Stopwatch stamp {cost.StopwatchNs:F1} ns"));
    var (sep, sib) = PingPong();
    Console.WriteLine(string.Create(CultureInfo.InvariantCulture, $"hardware limit (round trip): separate cores {2 * sep:F1} ns, sibling threads {(sib > 0 ? $"{2 * sib:F1} ns" : "n/a")}"));
}

(double, double) PingPong()
{
    var sep = Native.PingPong(cpus.Engine, cpus.SeparateCaller, 2_000_000);
    var sib = cpus.SiblingCaller >= 0 ? Native.PingPong(cpus.Engine, cpus.SiblingCaller, 2_000_000) : -1;
    return (sep, sib);
}

Settings Make(int runs, int ops, int warmup, string scenarios) => new(
    opt.Int("runs") ?? runs,
    opt.Int("ops") ?? ops,
    opt.Int("warmup") ?? warmup,
    opt.Int("seed") ?? 951,
    opt.Int("max-payload") ?? 64,
    (uint)(opt.Int("spin-ns") ?? 50_000),
    (opt.Str("scenarios") ?? scenarios).Split(',').Select(Scenario.Parse).ToList(),
    opt.Str("designs")?.Split(',').ToHashSet(),
    opt.Str("out") ?? Path.Combine(Environment.CurrentDirectory, "transport-spike-results"));

void Run()
{
    var o = Make(30, 1_000_000, 50_000, "1x1,64x1,1x8,1x64,64x8,64x64");
    Directory.CreateDirectory(o.Out);
    var cost = Stats.StampCost(nsPerTick);
    var pp = PingPong();
    var rows = Bench.Measure(o, cpus, nsPerTick, Console.WriteLine, null);
    var report = Bench.Report(o, cpus, nsPerTick, cost, pp, rows);
    File.WriteAllText(Path.Combine(o.Out, "summary.md"), report);
    Bench.WriteCsv(Path.Combine(o.Out, "runs.csv"), rows);
    Bench.WriteMeta(Path.Combine(o.Out, "meta.txt"), opt.Str("label") ?? Bench.MachineName(), o, cpus, nsPerTick, cost, pp);
    Console.WriteLine();
    Console.WriteLine(report);
}

void Demo()
{
    var o = Make(5, 100_000, 10_000, "1x1");
    var cost = Stats.StampCost(nsPerTick);
    var pp = PingPong();
    Console.WriteLine($"CrossDB C ABI transport spike (JAM-951) on {Bench.MachineName()}");
    Console.WriteLine(string.Create(CultureInfo.InvariantCulture, $"hardware limit: {2 * pp.Item1:F0} ns round trip between cores; stamp cost {cost.CounterNs:F1} ns"));
    Console.WriteLine();
    var rows = Bench.Measure(o, cpus, nsPerTick, line => Console.WriteLine("  " + line), null);
    Console.WriteLine();
    Console.WriteLine(Bench.Report(o, cpus, nsPerTick, cost, pp, rows));
    var proven = rows.FirstOrDefault(r => r.Design.Key == "proven");
    if (proven == null) return;
    var winners = rows.Where(r => r.Design.Role.StartsWith("candidate", StringComparison.Ordinal))
        .Select(r => (r, Stats.Decide(proven.P99, r.P99)))
        .Where(x => x.Item2.Wins)
        .OrderBy(x => x.r.P99.Point)
        .ToList();
    Console.WriteLine(winners.Count == 0
        ? "Verdict (demo-sized run): no candidate meets rule 18's bar against the proven design."
        : string.Create(CultureInfo.InvariantCulture, $"Verdict (demo-sized run): {winners[0].r.Design.Name} ({winners[0].r.Design.Role}) beats the proven design's p99 by {winners[0].Item2.Improvement * 100:F0}%, intervals apart."));
}

file sealed class Options(Dictionary<string, string> values)
{
    public static Options Parse(string[] a)
    {
        var d = new Dictionary<string, string>();
        for (var i = 0; i + 1 < a.Length; i += 2)
        {
            if (!a[i].StartsWith("--", StringComparison.Ordinal)) throw new ArgumentException($"expected an option, got '{a[i]}'");
            d[a[i][2..]] = a[i + 1];
        }
        return new Options(d);
    }

    public int? Int(string key) => values.TryGetValue(key, out var v) ? int.Parse(v, CultureInfo.InvariantCulture) : null;

    public string? Str(string key) => values.GetValueOrDefault(key);
}
