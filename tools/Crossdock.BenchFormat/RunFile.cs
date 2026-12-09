namespace Crossdock.BenchFormat;

public sealed record RunInfo(
    string Id, string? Commit, string? Date, ulong UnixS, ulong Seed, ulong Rounds, ulong RoundUs, string Clock,
    double OverheadNs, ulong Cpu, string Priority, string? Noisy, string? Plant, string Suites);

public sealed record MachineInfo(
    string Class, string CpuModel, ulong Cores, ulong Threads, ulong MemoryGib, string Disk, string Os, string Arch,
    string OsBuild, string Rustc, string Microcode);

public sealed record StateInfo(
    string Governor, string Turbo, string PowerPlan, double? Busy, double? Load1, double? TemperatureC);

public sealed record ClockInfo(
    bool Usable, double? ReadNs, double? ResolutionNs, double? TicksPerNs, double? CalibrationSpread, string? Reason);

public sealed record BenchRecord(
    string Name, string Kind, string Role, string? BoundedBy, ulong Elements, ulong Bytes,
    double? MedianNs, double? MedianLow, double? MedianHigh, double? MedianCoverage,
    double? P99Ns, double? P99Low, double? P99High, double? P99Coverage, double? P999Ns,
    ulong OpsPerRound, ulong WarmupMs, bool Steady, double Planted, string? Refused, IReadOnlyList<double> Samples);

public sealed record VerdictRecord(
    string Name, string Result, ulong BaselineRuns, double? BaselineMedianNs, double? Change, double? PValue,
    double Threshold);

public sealed record GateRecord(string Name, string Limit, double Ratio, double Threshold, double? PValue, string Result);

/// <summary>One run file, <c>bench-result/1</c> (wiki CrossDB-Bench-Result-Format, "Run file"). <see cref="Parse"/>
/// rejects everything the Rust parser in <c>crossdb-bench-format</c> rejects, with the same line and field.</summary>
public sealed record RunFile(
    RunInfo Run, MachineInfo Machine, StateInfo Before, StateInfo After, ClockInfo Instant, ClockInfo Counter,
    IReadOnlyList<BenchRecord> Benches, IReadOnlyList<VerdictRecord> Verdicts, IReadOnlyList<GateRecord> Gates)
{
    public const string Header = "crossdb-bench-result 1";

    public static readonly string[] VerdictResults = ["pass", "watch", "regression", "faster", "no-baseline", "noisy"];
    public static readonly string[] GateResults = ["pass", "fail"];

    private static readonly string[] RunKeys =
        ["id", "commit", "date", "unix_s", "seed", "rounds", "round_us", "clock", "overhead_ns", "cpu", "priority", "noisy", "plant", "suites"];
    private static readonly string[] MachineKeys =
        ["class", "cpu_model", "cores", "threads", "memory_gib", "disk", "os", "arch", "os_build", "rustc", "microcode"];
    private static readonly string[] StateKeys = ["when", "governor", "turbo", "power_plan", "busy", "load1", "temperature_c"];
    private static readonly string[] ClockKeys = ["kind", "usable", "read_ns", "resolution_ns", "ticks_per_ns", "calibration_spread", "reason"];
    private static readonly string[] BenchKeys =
    [
        "name", "kind", "role", "bounded_by", "elements", "bytes", "median_ns", "median_low", "median_high", "median_coverage",
        "p99_ns", "p99_low", "p99_high", "p99_coverage", "p999_ns", "ops_per_round", "warmup_ms", "steady", "planted", "refused",
    ];
    private static readonly string[] SamplesKeys = ["name", "values"];
    private static readonly string[] VerdictKeys = ["name", "result", "baseline_runs", "baseline_median_ns", "change", "p_value", "threshold"];
    private static readonly string[] GateKeys = ["name", "limit", "ratio", "threshold", "p_value", "result"];

    /// <summary>The benchmark called <paramref name="name"/>, if the run has it.</summary>
    public BenchRecord? Bench(string name) => Benches.FirstOrDefault(b => b.Name == name);

    /// <summary>Parses a file's bytes as the Rust reader does: strict UTF-8, with a byte order mark kept (so it fails
    /// the header check) and invalid UTF-8 rejected.</summary>
    public static RunFile Parse(byte[] bytes) => Parse(Syntax.Decode(bytes));

    public static RunFile Parse(string text)
    {
        var lines = Syntax.Lines(text, Header).Select(l => Syntax.Tokenize(l.Number, l.Text)).ToList();
        var pos = 0;
        RecordLine Next(string what) =>
            pos < lines.Count ? lines[pos++] : throw new BenchFormatException(0, null, $"the file ends before its {what} record");

        var f = new Fields(Next("run"), "run", RunKeys);
        var run = new RunInfo(f.Text(0), f.OptText(1), f.OptText(2), f.Int(3), f.Int(4), f.Int(5), f.Int(6),
            f.OneOf(7, "instant", "counter"), f.Number(8), f.Int(9), f.Text(10), f.OptText(11), f.OptText(12), f.Text(13));
        f = new Fields(Next("machine"), "machine", MachineKeys);
        var machine = new MachineInfo(f.Text(0), f.Text(1), f.Int(2), f.Int(3), f.Int(4), f.Text(5), f.Text(6), f.Text(7),
            f.Text(8), f.Text(9), f.Text(10));
        var before = State(Next("state"), "before");
        var after = State(Next("state"), "after");
        var instant = Clock(Next("clock"), "instant");
        var counter = Clock(Next("clock"), "counter");

        var benches = new List<BenchRecord>();
        // The names so far, so the duplicate and reference checks are linear in the file.
        var names = new HashSet<string>(StringComparer.Ordinal);
        var verdicts = new List<VerdictRecord>();
        var gates = new List<GateRecord>();
        RecordLine end;
        while (true)
        {
            var l = Next("end");
            if (l.Kind == "bench" && verdicts.Count == 0 && gates.Count == 0)
            {
                var b = Bench(l, Next("samples"));
                if (!names.Add(b.Name))
                    throw new BenchFormatException(l.Number, "bench.name", $"\"{b.Name}\" appears twice");
                benches.Add(b);
            }
            else if (l.Kind == "verdict" && gates.Count == 0)
            {
                var v = new Fields(l, "verdict", VerdictKeys);
                var verdict = new VerdictRecord(v.Text(0), v.OneOf(1, VerdictResults), v.Int(2), v.OptNumber(3), v.OptNumber(4),
                    v.OptNumber(5), v.Number(6));
                if (!names.Contains(verdict.Name))
                    throw new BenchFormatException(l.Number, "verdict.name", $"\"{verdict.Name}\" is not a benchmark of this run");
                verdicts.Add(verdict);
            }
            else if (l.Kind == "gate")
            {
                var g = new Fields(l, "gate", GateKeys);
                var gate = new GateRecord(g.Text(0), g.Text(1), g.Number(2), g.Number(3), g.OptNumber(4), g.OneOf(5, GateResults));
                foreach (var (field, bench) in new[] { ("gate.name", gate.Name), ("gate.limit", gate.Limit) })
                    if (!names.Contains(bench))
                        throw new BenchFormatException(l.Number, field, $"\"{bench}\" is not a benchmark of this run");
                gates.Add(gate);
            }
            else if (l.Kind == "end")
            {
                end = l;
                break;
            }
            else
            {
                throw new BenchFormatException(l.Number, null, $"unexpected {l.Kind} record");
            }
        }
        var e = new Fields(end, "end", ["benches"]);
        if (e.Int(0) != (ulong)benches.Count)
            throw new BenchFormatException(end.Number, "end.benches", $"says {e.Text(0)}, the file has {benches.Count}");
        if (pos < lines.Count)
            throw new BenchFormatException(lines[pos].Number, null, "a record after the end record");
        return new RunFile(run, machine, before, after, instant, counter, benches, verdicts, gates);
    }

    private static StateInfo State(RecordLine line, string when)
    {
        var f = new Fields(line, "state", StateKeys);
        f.OneOf(0, when);
        return new StateInfo(f.Text(1), f.Text(2), f.Text(3), f.OptNumber(4), f.OptNumber(5), f.OptNumber(6));
    }

    private static ClockInfo Clock(RecordLine line, string kind)
    {
        var f = new Fields(line, "clock", ClockKeys);
        f.OneOf(0, kind);
        return new ClockInfo(f.Bool(1), f.OptNumber(2), f.OptNumber(3), f.OptNumber(4), f.OptNumber(5), f.OptText(6));
    }

    private static BenchRecord Bench(RecordLine bench, RecordLine samplesLine)
    {
        var f = new Fields(bench, "bench", BenchKeys);
        var name = f.Text(0);
        var kind = f.OneOf(1, "throughput", "latency");
        var role = f.OneOf(2, "measure", "limit");
        var boundedBy = f.OptText(3);
        var elements = f.Int(4);
        var bytes = f.Int(5);
        var medianNs = f.OptNumber(6);
        var medianLow = f.OptNumber(7);
        var medianHigh = f.OptNumber(8);
        var medianCoverage = f.OptNumber(9);
        var p99Ns = f.OptNumber(10);
        var p99Low = f.OptNumber(11);
        var p99High = f.OptNumber(12);
        var p99Coverage = f.OptNumber(13);
        var p999Ns = f.OptNumber(14);
        var opsPerRound = f.Int(15);
        var warmupMs = f.Int(16);
        var steady = f.Bool(17);
        var planted = f.Number(18);
        var refused = f.OptText(19);
        if (refused is not null && new[] { medianNs, medianLow, medianHigh, medianCoverage, p99Ns, p99Low, p99High, p99Coverage, p999Ns }.Any(v => v is not null))
            throw new BenchFormatException(bench.Number, "bench.refused", "a refused benchmark has no statistics");

        var s = new Fields(samplesLine, "samples", SamplesKeys);
        if (s.Text(0) != name)
            throw new BenchFormatException(samplesLine.Number, "samples.name",
                $"\"{s.Text(0)}\" does not follow its bench record \"{name}\"");
        var samples = new List<double>();
        if (s.OptText(1) is { } values)
        {
            var parts = values.Split(',');
            for (var i = 0; i < parts.Length; i++)
                samples.Add(Syntax.Number(parts[i]) ?? throw new BenchFormatException(samplesLine.Number, "samples.values",
                    $"value {i}, \"{parts[i]}\", is not a finite number"));
        }
        if ((refused is not null) != (samples.Count == 0))
            throw new BenchFormatException(samplesLine.Number, "samples.values",
                "a measured benchmark has samples and a refused one has none");
        return new BenchRecord(name, kind, role, boundedBy, elements, bytes, medianNs, medianLow, medianHigh, medianCoverage,
            p99Ns, p99Low, p99High, p99Coverage, p999Ns, opsPerRound, warmupMs, steady, planted, refused, samples);
    }
}
