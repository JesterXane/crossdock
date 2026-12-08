using System.Diagnostics;
using System.Globalization;
using BenchmarkDotNet.Environments;
using Microsoft.Data.Sqlite;

namespace Crossdock.Messaging.Benchmarks;

/// <summary>
/// MSG 9 end to end, in real time, on <see cref="OutboxFixture"/> (a fresh host on fresh files for every run), in each
/// journal mode at synchronous=FULL, with the hardware floor measured on the same disk (the temp directory):
/// <list type="bullet">
/// <item>floor: a 4 KiB write + FileStream.Flush(true) (FlushFileBuffers on Windows, fsync on Linux), and a 1-row SQLite
/// INSERT commit in each journal mode, one connection, one at a time;</item>
/// <item>saturation: 8 concurrent writers write 1,000 orders (each with its event) as fast as they can; events/s from the
/// first write's start to the last event handled, and the time from each commit to its handling;</item>
/// <item>fixed rate: 500 orders offered at one rate below saturation (half the slower mode's median saturation rate, the
/// same rate for both modes; open loop: each write starts on schedule whether or not the one before it has finished).</item>
/// </list>
/// Every run starts with 200 warmup events. Five runs of each; the tables give the median and the range (min–max) over runs.
/// Commit = the producer's SaveChanges returned. Published = the dispatcher's publish to the broker returned. Handled =
/// the handler's inbox commit and ack returned (IEventingProbe.Handled).
/// <para>
/// Failures are reported, not hidden: a write that throws (for example SQLite's "database is locked") is not retried (the
/// app's caller would get the exception); it is counted, and its event (rolled back) is not waited for. The host's warnings
/// and errors are counted. A run whose host stops by itself (a background service failed) is reported as failed.
/// </para>
/// <para>
/// Stages (from <see cref="StageInterceptor"/> and the probe): write = prep (EF, the aggregate-sequence read), lock (BEGIN
/// IMMEDIATE returned), SQL, commit; dispatcher = commit→about to publish (pickup), publish (broker append), its delete
/// transaction; handler = queue wait (published→its BEGIN), lock, inbox lookup + decode, save, commit, ack; and the cycle
/// time of the dispatcher and the handler runner (median gap between consecutive publishes / handlings: 1000 / cycle is the
/// stage's rate while it has a backlog).
/// </para>
/// </summary>
internal static class OutboxEndToEnd
{
    public const string ReportPath = "BenchmarkDotNet.Artifacts/results/Crossdock.Messaging.Benchmarks.OutboxEndToEnd-report-github.md";
    public const string CsvPath = "BenchmarkDotNet.Artifacts/results/Crossdock.Messaging.Benchmarks.OutboxEndToEnd-runs.csv";

    private const int Writers = 8;
    private const int Warmup = 200;
    private static int Runs = 5;
    private static int SaturationEvents = 1_000;
    private static int RateEvents = 500;
    private static int FloorIterations = 2_000;
    private static readonly TimeSpan RunTimeout = TimeSpan.FromMinutes(4);
    private static readonly OutboxJournal[] Modes = [OutboxJournal.Wal, OutboxJournal.Delete];

    private static readonly string[] StageNames =
    [
        "write: prep (EF + sequence read)", "write: BEGIN (lock wait)", "write: SQL", "write: COMMIT",
        "dispatcher: commit→about to publish", "dispatcher: publish (broker)", "dispatcher: delete tx BEGIN (lock wait)", "dispatcher: delete tx total",
        "dispatcher: cycle per event", "handler: published→BEGIN (queue wait)", "handler: BEGIN (lock wait)", "handler: inbox lookup + decode",
        "handler: save (inbox row + change log)", "handler: COMMIT", "handler: ack", "handler: gap to next (poll)", "handler: cycle per event",
        "write: BEGIN (lock wait) p99", "write: BEGIN (lock wait) max", "dispatcher: delete tx BEGIN (lock wait) max",
        "writes/s (first start → last commit)", "dispatcher: events/s (first → last publish)", "handler: events/s (first → last handled)",
        "write: BEGINs that waited ≥ 100 ms (count)", "dispatcher: delete BEGINs that waited ≥ 100 ms (count)", "handler: BEGINs that waited ≥ 100 ms (count)",
        "write: SQL commands ≥ 100 ms (count)", "dispatcher: SQL commands ≥ 100 ms (count)", "handler: SQL commands ≥ 100 ms (count)",
    ];

    private sealed record Run(
        string Mode, string Kind, int Number, int Attempted, int Failed, string? Fault, IReadOnlyDictionary<string, int> Logs,
        double EventsPerSecond, double[] Write, double[] ToPublished, double[] PublishedToHandled, double[] ToHandled, Dictionary<string, double> Stages)
    {
        public bool Ok => Fault is null;
    }

    /// <summary>The benchmark; <paramref name="smoke"/> runs each part once, small, to check the harness (not results).</summary>
    public static async Task RunAsync(bool smoke = false)
    {
        if (smoke)
            (Runs, SaturationEvents, RateEvents, FloorIterations) = (1, 200, 100, 200);

        var report = new List<string> { "```", "" };
        report.AddRange(HostEnvironmentInfo.GetCurrent().ToFormattedString());
        using (var probe = new SqliteConnection("Data Source=:memory:"))
        {
            probe.Open();
            report.Add($"SQLite {SqliteJournal.Scalar(probe, "select sqlite_version()")}; synchronous left at the build default ({SqliteJournal.Scalar(probe, "PRAGMA synchronous;")} = FULL) in both modes, as in the app.");
        }

        report.Add($"Disk: the temp directory ({TempDirectoryForReport()}). {Runs} runs of each; median (min–max) over runs.");
        report.AddRange(["", "```", ""]);

        var floorDirectory = BenchmarkLogs.NewDirectory();
        Directory.CreateDirectory(floorDirectory);
        report.AddRange(["| Floor | p50 ms | p99 ms | ops/s |", "| -- | --: | --: | --: |"]);
        report.Add(Floor("4 KiB write + Flush(true)", () => FlushLoop(floorDirectory)));
        foreach (var mode in Modes)
            report.Add(Floor($"1-row SQLite commit, {Name(mode)}", () => CommitLoop(floorDirectory, mode)));
        BenchmarkLogs.Delete(floorDirectory);

        var runs = new List<Run>();
        for (var number = 1; number <= Runs; number++)
        {
            foreach (var mode in Modes)
                runs.Add(await OneAsync(mode, "saturation", number, null));
        }

        var saturated = Modes.Select(m => runs.Where(r => r.Ok && r.Kind == "saturation" && r.Mode == Name(m)).Select(r => r.EventsPerSecond).ToArray()).ToArray();
        var rate = saturated.All(s => s.Length > 0) ? Math.Floor(0.5 * saturated.Min(Median)) : 10;
        for (var number = 1; number <= Runs; number++)
        {
            foreach (var mode in Modes)
                runs.Add(await OneAsync(mode, "fixed", number, rate));
        }

        report.AddRange([
            "",
            "| End to end | Journal | runs ok | writes failed | events/s | write p50 ms | write p99 ms | commit→published p50 ms | published→handled p50 ms | commit→handled p50 ms | commit→handled p99 ms |",
            "| -- | -- | --: | --: | --: | --: | --: | --: | --: | --: | --: |",
        ]);
        foreach (var group in runs.GroupBy(r => (r.Kind, r.Mode)))
        {
            var all = group.ToList();
            var g = all.Where(r => r.Ok).ToList();
            var kind = group.Key.Kind == "fixed" ? $"{RateEvents:N0} events offered at {rate.ToString(CultureInfo.InvariantCulture)}/s" : $"saturation, {Writers} writers, {SaturationEvents:N0} events";
            var failed = $"{all.Sum(r => r.Failed)} of {all.Sum(r => r.Attempted):N0}";
            if (g.Count == 0)
            {
                report.Add($"| {kind} | {group.Key.Mode} | 0 of {all.Count} | {failed} | – | – | – | – | – | – | – |");
                continue;
            }

            report.Add($"| {kind} | {group.Key.Mode} | {g.Count} of {all.Count} | {failed} | {Spread(g.Select(r => r.EventsPerSecond), "N1")} | {Spread(g.Select(r => P(r.Write, 0.5)), "N2")} | {Spread(g.Select(r => P(r.Write, 0.99)), "N2")} | {Spread(g.Select(r => P(r.ToPublished, 0.5)), "N2")} | {Spread(g.Select(r => P(r.PublishedToHandled, 0.5)), "N2")} | {Spread(g.Select(r => P(r.ToHandled, 0.5)), "N2")} | {Spread(g.Select(r => P(r.ToHandled, 0.99)), "N2")} |");
        }

        var groups = runs.Where(r => r.Ok).GroupBy(r => (r.Kind, r.Mode)).ToList();
        report.AddRange([
            "",
            "Stages, per run (ms are the run's p50 unless the row says p99, max, a rate or a count; median (min–max) over the runs that completed):",
            "",
            $"| Stage | {string.Join(" | ", groups.Select(g => $"{g.Key.Kind}, {g.Key.Mode}"))} |",
            $"| -- |{string.Concat(groups.Select(_ => " --: |"))}",
        ]);
        foreach (var stage in StageNames)
            report.Add($"| {stage} | {string.Join(" | ", groups.Select(g => StageCell(g, stage)))} |");

        report.AddRange(["", "Failures and the host's warnings and errors, per run:", ""]);
        foreach (var run in runs)
        {
            var logs = run.Logs.Count == 0 ? "no warnings or errors" : string.Join("; ", run.Logs.OrderBy(l => l.Key, StringComparer.Ordinal).Select(l => $"{l.Value} × {l.Key}"));
            report.Add($"- {run.Kind}, {run.Mode}, run {run.Number}: {run.Failed} of {run.Attempted} writes failed{(run.Fault is null ? "" : $"; RUN FAILED: {run.Fault}")}; {logs}");
        }

        Directory.CreateDirectory(Path.GetDirectoryName(ReportPath)!);
        await File.WriteAllLinesAsync(ReportPath, report);
        await File.WriteAllLinesAsync(CsvPath, [
            "journal,kind,run,ok,writes,writes_failed,events_per_s,write_p50_ms,write_p99_ms,commit_to_published_p50_ms,commit_to_published_p99_ms,published_to_handled_p50_ms,published_to_handled_p99_ms,commit_to_handled_p50_ms,commit_to_handled_p99_ms," + string.Join(',', StageNames.Select(n => '"' + n + " p50 ms\"")),
            .. runs.Select(r => string.Join(',', r.Mode, r.Kind, r.Number, r.Ok, r.Attempted, r.Failed, F(r.EventsPerSecond), F(P(r.Write, 0.5)), F(P(r.Write, 0.99)), F(P(r.ToPublished, 0.5)), F(P(r.ToPublished, 0.99)),
                F(P(r.PublishedToHandled, 0.5)), F(P(r.PublishedToHandled, 0.99)), F(P(r.ToHandled, 0.5)), F(P(r.ToHandled, 0.99)),
                string.Join(',', StageNames.Select(n => r.Stages.TryGetValue(n, out var v) ? F(v) : "")))),
        ]);
        Console.WriteLine(string.Join(Environment.NewLine, report));
        Console.WriteLine($"written: {ReportPath}{Environment.NewLine}         {CsvPath}");
    }

    /// <summary>The temp directory, with the user's home directory shown as "~", so a published report shows no account name.</summary>
    private static string TempDirectoryForReport()
    {
        var temp = Path.GetTempPath();
        var home = Environment.GetFolderPath(Environment.SpecialFolder.UserProfile);
        return home.Length > 0 && temp.StartsWith(home, StringComparison.OrdinalIgnoreCase) ? "~" + temp[home.Length..] : temp;
    }

    private static async Task<Run> OneAsync(OutboxJournal mode, string kind, int number, double? rate)
    {
        await using var fixture = await OutboxFixture.StartAsync(mode);
        var recorder = fixture.Recorder;
        string? fault;
        recorder.Reset(Warmup);
        await SaturateAsync(fixture);
        fault = await WaitAsync(fixture);
        var warmupFailed = recorder.Failures;
        fixture.Logs.Reset();
        if (fault is null)
        {
            recorder.Reset(kind == "fixed" ? RateEvents : SaturationEvents);
            fixture.Stages.ResetRun();
            if (kind == "fixed")
                await FixedRateAsync(fixture, rate!.Value);
            else
                await SaturateAsync(fixture);
            fault = await WaitAsync(fixture);
        }
        else
        {
            fault = $"warmup: {fault}";
        }

        var logs = new Dictionary<string, int>(fixture.Logs.Snapshot());
        if (warmupFailed > 0 && fault?.StartsWith("warmup", StringComparison.Ordinal) != true)
            logs["warmup writes failed (not in this run's counts)"] = warmupFailed;
        var ok = Enumerable.Range(0, recorder.Ids.Length).Where(i => !recorder.Failed[i] && recorder.Handled[i] != 0).ToArray();
        if (fault is not null || ok.Length == 0)
        {
            var failedRun = new Run(Name(mode), kind, number, recorder.Ids.Length, recorder.Failures, fault ?? "no event was handled", logs, 0, [0], [0], [0], [0], []);
            Console.WriteLine($"  {failedRun.Mode} {failedRun.Kind} run {number}: FAILED ({failedRun.Fault}); {failedRun.Failed} writes failed");
            return failedRun;
        }

        long first = long.MaxValue, last = 0;
        foreach (var i in ok)
        {
            first = Math.Min(first, recorder.Start[i]);
            last = Math.Max(last, recorder.Handled[i]);
        }

        double[] Of(Func<int, double> f) => [.. ok.Select(f)];
        var write = Of(i => Ms(recorder.Committed[i] - recorder.Start[i]));
        var toPublished = Of(i => Ms(recorder.Published[i] - recorder.Committed[i]));
        var publishedToHandled = Of(i => Ms(recorder.Handled[i] - recorder.Published[i]));
        var toHandled = Of(i => Ms(recorder.Handled[i] - recorder.Committed[i]));
        var stages = Stages(fixture, ok);
        var run = new Run(Name(mode), kind, number, recorder.Ids.Length, recorder.Failures, null, logs, ok.Length / (Ms(last - first) / 1000), write, toPublished, publishedToHandled, toHandled, stages);
        Console.WriteLine($"  {run.Mode} {run.Kind} run {number}: {run.EventsPerSecond:N1} events/s, commit→handled p50 {P(toHandled, 0.5):N2} ms p99 {P(toHandled, 0.99):N2} ms; " +
            $"{run.Failed} writes failed; dispatcher cycle {stages.GetValueOrDefault("dispatcher: cycle per event"):N2} ms, handler cycle {stages.GetValueOrDefault("handler: cycle per event"):N2} ms" +
            (logs.Count == 0 ? "" : $"; {logs.Values.Sum()} warnings/errors"));
        return run;
    }

    /// <summary>Waits until every expected event is handled; the reason when the host stopped by itself or the wait timed out.</summary>
    private static async Task<string?> WaitAsync(OutboxFixture fixture)
    {
        var done = await Task.WhenAny(fixture.Recorder.AllHandled, fixture.HostStopping, Task.Delay(RunTimeout));
        if (done == fixture.Recorder.AllHandled)
            return null;
        var handled = fixture.Recorder.Handled.Count(h => h != 0);
        return done == fixture.HostStopping
            ? $"the host stopped by itself (a background service failed) with {handled} of {fixture.Recorder.Ids.Length} handled"
            : $"timed out after {RunTimeout.TotalMinutes} min with {handled} of {fixture.Recorder.Ids.Length} handled";
    }

    private static Dictionary<string, double> Stages(OutboxFixture fixture, int[] ok)
    {
        var r = fixture.Recorder;
        var stages = new Dictionary<string, double>();
        void Add(string name, IEnumerable<double> values)
        {
            var v = values.ToArray();
            if (v.Length > 0)
                stages[name] = P(v, 0.5);
        }

        var writes = ok.Where(i => r.WriteTx[i] is { CommitDone: > 0 }).ToArray();
        Add(StageNames[0], writes.Select(i => Ms(r.WriteTx[i]!.BeginStart - r.Start[i])));
        Add(StageNames[1], writes.Select(i => Ms(r.WriteTx[i]!.BeginDone - r.WriteTx[i]!.BeginStart)));
        Add(StageNames[2], writes.Select(i => Ms(r.WriteTx[i]!.CommitStart - r.WriteTx[i]!.BeginDone)));
        Add(StageNames[3], writes.Select(i => Ms(r.WriteTx[i]!.CommitDone - r.WriteTx[i]!.CommitStart)));
        Add(StageNames[4], ok.Where(i => r.BeforePublish[i] != 0).Select(i => Ms(r.BeforePublish[i] - r.Committed[i])));
        Add(StageNames[5], ok.Where(i => r.BeforePublish[i] != 0).Select(i => Ms(r.Published[i] - r.BeforePublish[i])));
        var deletes = fixture.Stages.DispatcherDeletes.Where(d => d.CommitDone > 0).ToArray();
        Add(StageNames[6], deletes.Select(d => Ms(d.BeginDone - d.BeginStart)));
        Add(StageNames[7], deletes.Select(d => Ms(d.CommitDone - d.BeginStart)));
        Add(StageNames[8], Gaps(ok.Select(i => r.Published[i])));
        var handled = ok.Where(i => r.HandleTx[i] is { CommitDone: > 0 }).ToArray();
        Add(StageNames[9], handled.Select(i => Ms(r.HandleTx[i]!.BeginStart - r.Published[i])));
        Add(StageNames[10], handled.Select(i => Ms(r.HandleTx[i]!.BeginDone - r.HandleTx[i]!.BeginStart)));
        Add(StageNames[11], handled.Select(i => Ms(r.Body[i] - r.HandleTx[i]!.BeginDone)));
        Add(StageNames[12], handled.Select(i => Ms(r.HandleTx[i]!.CommitStart - r.Body[i])));
        Add(StageNames[13], handled.Select(i => Ms(r.HandleTx[i]!.CommitDone - r.HandleTx[i]!.CommitStart)));
        Add(StageNames[14], handled.Select(i => Ms(r.Handled[i] - r.HandleTx[i]!.CommitDone)));
        var order = handled.OrderBy(i => r.Handled[i]).ToArray();
        Add(StageNames[15], order.Zip(order.Skip(1)).Select(p => Ms(r.HandleTx[p.Second]!.BeginStart - r.Handled[p.First])));
        Add(StageNames[16], Gaps(ok.Select(i => r.Handled[i])));
        double[] writeBegin = [.. writes.Select(i => Ms(r.WriteTx[i]!.BeginDone - r.WriteTx[i]!.BeginStart))];
        double[] deleteBegin = [.. deletes.Select(d => Ms(d.BeginDone - d.BeginStart))];
        double[] handlerBegin = [.. handled.Select(i => Ms(r.HandleTx[i]!.BeginDone - r.HandleTx[i]!.BeginStart))];
        if (writeBegin.Length > 0)
        {
            stages[StageNames[17]] = P(writeBegin, 0.99);
            stages[StageNames[18]] = writeBegin.Max();
        }

        if (deleteBegin.Length > 0)
            stages[StageNames[19]] = deleteBegin.Max();
        stages[StageNames[20]] = Rate(ok.Select(i => r.Start[i]).Min(), ok.Select(i => r.Committed[i]).Max(), ok.Length);
        stages[StageNames[21]] = Rate(ok.Select(i => r.Published[i]).Min(), ok.Select(i => r.Published[i]).Max(), ok.Length - 1);
        stages[StageNames[22]] = Rate(ok.Select(i => r.Handled[i]).Min(), ok.Select(i => r.Handled[i]).Max(), ok.Length - 1);
        stages[StageNames[23]] = writeBegin.Count(w => w >= 100);
        stages[StageNames[24]] = deleteBegin.Count(w => w >= 100);
        stages[StageNames[25]] = handlerBegin.Count(w => w >= 100);
        foreach (var (role, index) in new[] { ("write", 26), ("dispatcher", 27), ("handler", 28) })
            stages[StageNames[index]] = fixture.Stages.Commands.TryGetValue(role, out var commands) ? commands.Count(c => c >= 100) : 0;
        return stages;
    }

    private static string StageCell(IEnumerable<Run> runs, string stage)
    {
        var values = runs.Where(r => r.Stages.ContainsKey(stage)).Select(r => r.Stages[stage]).ToArray();
        return values.Length > 0 ? Spread(values, "N2") : "–";
    }

    private static double Rate(long first, long last, int count) => last > first ? count / (Ms(last - first) / 1000) : 0;

    /// <summary>The gaps (ms) between consecutive times, in time order.</summary>
    private static IEnumerable<double> Gaps(IEnumerable<long> times)
    {
        var sorted = times.Where(t => t != 0).Order().ToArray();
        return sorted.Zip(sorted.Skip(1)).Select(p => Ms(p.Second - p.First));
    }

    private static async Task SaturateAsync(OutboxFixture fixture)
    {
        var ids = fixture.Recorder.Ids;
        var next = -1;
        await Task.WhenAll(Enumerable.Range(0, Writers).Select(_ => Task.Run(async () =>
        {
            int i;
            while ((i = Interlocked.Increment(ref next)) < ids.Length)
            {
                fixture.Recorder.Start[i] = Stopwatch.GetTimestamp();
                await WriteOrFailAsync(fixture, i);
            }
        })));
    }

    /// <summary>One write, not retried: SQLite's busy/locked error is counted as a failed write (the app's caller would get it).</summary>
    private static async Task WriteOrFailAsync(OutboxFixture fixture, int i)
    {
        try
        {
            await fixture.WriteAsync(fixture.Recorder.Ids[i]);
        }
        catch (Exception e) when (OutboxFixture.IsLocked(e))
        {
            fixture.Recorder.Fail(i);
            Console.WriteLine($"    write {i} failed after {Stopwatch.GetElapsedTime(fixture.Recorder.Start[i]).TotalSeconds:N1} s: {e.GetType().Name}: {e.Message}");
        }
    }

    /// <summary>Starts write i at t0 + i / rate on a pacing thread (open loop); waits for every write to return.</summary>
    private static async Task FixedRateAsync(OutboxFixture fixture, double rate)
    {
        var ids = fixture.Recorder.Ids;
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
                fixture.Recorder.Start[index] = Stopwatch.GetTimestamp();
                tasks[index] = Task.Run(() => WriteOrFailAsync(fixture, index));
            }
        }) { IsBackground = true, Name = "msg9-pacer" };
        pacer.Start();
        await Task.Run(pacer.Join);
        await Task.WhenAll(tasks);
    }

    private static string Floor(string name, Func<double[]> loop)
    {
        loop(); // warmup
        var runs = Enumerable.Range(0, Runs).Select(_ => loop()).ToList();
        var row = $"| {name} | {Spread(runs.Select(r => P(r, 0.5)), "N3")} | {Spread(runs.Select(r => P(r, 0.99)), "N3")} | {Spread(runs.Select(r => r.Length / (r.Sum() / 1000)), "N0")} |";
        Console.WriteLine(row);
        return row;
    }

    private static double[] FlushLoop(string directory)
    {
        var path = Path.Combine(directory, $"flush-{Guid.NewGuid():N}.bin");
        var block = new byte[4096];
        new Random(164).NextBytes(block);
        var samples = new double[FloorIterations];
        using (var file = new FileStream(path, FileMode.CreateNew, FileAccess.Write, FileShare.None, 1, FileOptions.None))
        {
            for (var i = 0; i < samples.Length; i++)
            {
                var start = Stopwatch.GetTimestamp();
                file.Write(block);
                file.Flush(flushToDisk: true);
                samples[i] = Stopwatch.GetElapsedTime(start).TotalMilliseconds;
            }
        }

        File.Delete(path);
        return samples;
    }

    private static double[] CommitLoop(string directory, OutboxJournal mode)
    {
        var path = Path.Combine(directory, $"commit-{Guid.NewGuid():N}.db");
        SqliteJournal.Prepare(path, mode);
        var samples = new double[FloorIterations];
        using (var connection = new SqliteConnection(new SqliteConnectionStringBuilder { DataSource = path, Pooling = false }.ToString()))
        {
            connection.Open();
            SqliteJournal.Scalar(connection, "CREATE TABLE t (id INTEGER PRIMARY KEY, v BLOB NOT NULL);");
            using var insert = connection.CreateCommand();
            insert.CommandText = "INSERT INTO t (v) VALUES ($v);";
            insert.Parameters.Add("$v", SqliteType.Blob).Value = new byte[64];
            for (var i = 0; i < samples.Length; i++)
            {
                var start = Stopwatch.GetTimestamp();
                using var transaction = connection.BeginTransaction();
                insert.Transaction = transaction;
                insert.ExecuteNonQuery();
                transaction.Commit();
                samples[i] = Stopwatch.GetElapsedTime(start).TotalMilliseconds;
            }
        }

        SqliteConnection.ClearAllPools();
        return samples;
    }

    private static string Name(OutboxJournal mode) => mode == OutboxJournal.Wal ? "WAL + FULL" : "DELETE + FULL (app today)";

    private static double Ms(long ticks) => ticks * 1000.0 / Stopwatch.Frequency;

    private static double P(double[] values, double p)
    {
        var sorted = values.Order().ToArray();
        return sorted[Math.Clamp((int)Math.Ceiling(p * sorted.Length) - 1, 0, sorted.Length - 1)];
    }

    private static double Median(double[] values)
    {
        var sorted = values.Order().ToArray();
        return sorted.Length % 2 == 1 ? sorted[sorted.Length / 2] : (sorted[sorted.Length / 2 - 1] + sorted[sorted.Length / 2]) / 2;
    }

    private static string Spread(IEnumerable<double> values, string format)
    {
        var all = values.ToArray();
        return $"{Median(all).ToString(format, CultureInfo.InvariantCulture)} ({all.Min().ToString(format, CultureInfo.InvariantCulture)}–{all.Max().ToString(format, CultureInfo.InvariantCulture)})";
    }

    private static string F(double value) => value.ToString("F3", CultureInfo.InvariantCulture);
}
