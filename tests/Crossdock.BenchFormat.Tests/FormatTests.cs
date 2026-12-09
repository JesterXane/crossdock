using System.Text;

namespace Crossdock.BenchFormat.Tests;

/// <summary>The C# reader against the Rust writer's committed golden files (crossdb/testing/crossdb-bench-format/golden)
/// and against the Rust parser's rejection cases (crossdb-bench-format's <c>bad_files_are_rejected_...</c> test).</summary>
public class FormatTests
{
    private static string Golden(string path)
    {
        var dir = new DirectoryInfo(AppContext.BaseDirectory);
        while (dir is not null && !File.Exists(Path.Combine(dir.FullName, "Crossdock.slnx")))
            dir = dir.Parent;
        var root = dir?.FullName ?? throw new InvalidOperationException("Crossdock.slnx not found.");
        // Read as bytes: the golden files are LF-only, whatever the checkout's settings.
        return Encoding.UTF8.GetString(File.ReadAllBytes(
            Path.Combine(root, "crossdb", "testing", "crossdb-bench-format", "golden", path)));
    }

    private static string Full => Golden("bench-result/v1/full.txt");

    [Fact]
    public void The_full_golden_run_reads_as_the_Rust_example()
    {
        var r = RunFile.Parse(Full);
        Assert.Equal("2026-12-09T03-17-00Z-0123456789ab", r.Run.Id);
        Assert.Equal("0123456789abcdef0123456789abcdef01234567", r.Run.Commit);
        Assert.Equal(1_796_786_220UL, r.Run.UnixS);
        Assert.Equal(35.16, r.Run.OverheadNs);
        Assert.Null(r.Run.Noisy);
        Assert.Equal("demo/b c=10", r.Run.Plant);
        Assert.Equal("linux-x86_64-4c8t-16g-0a1b2c3d", r.Machine.Class);
        Assert.Equal("intel_pstate no_turbo=0", r.Before.Turbo);
        Assert.Equal(51.5, r.After.TemperatureC);
        Assert.False(r.Counter.Usable);
        Assert.StartsWith("the time-stamp counter", r.Counter.Reason);
        Assert.Equal(2, r.Benches.Count);
        Assert.Equal([46.0, 46.25, 46.5], r.Benches[0].Samples);
        Assert.Equal("limit", r.Benches[0].Role);
        Assert.Equal("operation takes 3.0 ns, below the \"latency floor\"", r.Benches[1].Refused);
        Assert.Empty(r.Benches[1].Samples);
        var v = Assert.Single(r.Verdicts);
        Assert.Equal(("demo/a", "pass", 7UL, 0.0032537960954446845), (v.Name, v.Result, v.BaselineRuns, v.Change!.Value));
        var g = Assert.Single(r.Gates);
        Assert.Equal(("demo/a", "demo/b c", 0.75, "fail"), (g.Name, g.Limit, g.Ratio, g.Result));
        Assert.Equal(0.000020567667626491157, g.PValue);
    }

    [Fact]
    public void The_minimal_golden_run_reads()
    {
        var r = RunFile.Parse(Golden("bench-result/v1/minimal.txt"));
        Assert.Equal("local-1796786220", r.Run.Id);
        Assert.Null(r.Run.Commit);
        Assert.Equal("machine 45% busy before the run", r.Run.Noisy);
        Assert.Empty(r.Benches);
        Assert.Empty(r.Verdicts);
        Assert.Empty(r.Gates);
    }

    [Theory]
    [InlineData("bench-accepts/v1/empty.txt", 0)]
    [InlineData("bench-accepts/v1/entries.txt", 2)]
    public void The_golden_ledgers_read_and_write_back_byte_for_byte(string path, int count)
    {
        var text = Golden(path);
        var a = Accepts.Parse(text);
        Assert.Equal(count, a.Entries.Count);
        Assert.Equal(text, a.Write());
    }

    [Fact]
    public void A_ledger_appends_and_finds_the_latest_decision()
    {
        var a = Accepts.Parse(Golden("bench-accepts/v1/entries.txt"));
        Assert.Equal("not-a-regression", a.Decision("2026-12-10T03-17-00Z-89abcdef0123", "demo/b c"));
        a = a.Append(new Accept("2026-12-10T03-17-00Z-89abcdef0123", "demo/b c", "JAM-960", Accepts.Accepted));
        Assert.Equal("accepted", a.Decision("2026-12-10T03-17-00Z-89abcdef0123", "demo/b c"));
        Assert.EndsWith("accept run=2026-12-10T03-17-00Z-89abcdef0123 name=\"demo/b c\" ticket=JAM-960 decision=accepted\n", a.Write());
        Assert.Equal(a.Entries, Accepts.Parse(a.Write()).Entries);
        Assert.Throws<ArgumentException>(() => Accepts.Empty.Append(new Accept("r", "n", "t", "maybe")).Write());
    }

    private static string Edit(string text, string from, string to)
    {
        Assert.Contains(from, text);
        var at = text.IndexOf(from, StringComparison.Ordinal);
        return text[..at] + to + text[(at + from.Length)..];
    }

    public static TheoryData<string, string, int, string?, string> BadFiles()
    {
        const string extraVerdict =
            "\nverdict name=demo/a result=pass baseline_runs=0 baseline_median_ns=none change=none p_value=none threshold=0.05\nend ";
        return new()
        {
            { "crossdb-bench-result 1", "crossdb-bench-result 2", 1, null, "header" },
            { "\nmachine ", "\r\nmachine ", 2, null, "carriage return" },
            { "seed=14352393", "seed=014352393", 2, "run.seed", "not an integer" },
            { "overhead_ns=35.16", "overhead_ns=inf", 2, "run.overhead_ns", "finite" },
            { "clock=counter", "clock=sundial", 2, "run.clock", "not one of" },
            { " cores=4", " cores=-4", 3, "machine.cores", "not an integer" },
            { "state when=before", "state when=after", 4, "state.when", "not one of" },
            { "usable=true", "usable=yes", 6, "clock.usable", "true or false" },
            { "values=46,46.25,46.5", "values=46,x,46.5", 9, "samples.values", "value 1" },
            { "samples name=demo/a", "samples name=demo/z", 9, "samples.name", "does not follow" },
            { "result=pass", "result=fine", 12, "verdict.result", "not one of" },
            { "limit=\"demo/b c\"", "limit=demo/z", 13, "gate.limit", "not a benchmark of this run" },
            { "result=fail", "result=maybe", 13, "gate.result", "not one of" },
            { "\nend ", extraVerdict, 14, null, "unexpected verdict record" },
            { "end benches=2", "end benches=3", 14, "end.benches", "says 3" },
            { " elements=1 bytes=4096", " bytes=4096 elements=1", 8, null, "in that order" },
            { "\\\"latency floor\\\"", "\\qlatency floor\\\"", 10, "bench.refused", "bad escape" },
            { "governor=performance turbo", "governor=performance  turbo", 4, null, "one space" },
        };
    }

    [Theory]
    [MemberData(nameof(BadFiles))]
    public void Bad_files_are_rejected_with_the_Rust_parsers_line_field_and_reason(
        string from, string to, int line, string? field, string reason)
    {
        var e = Assert.Throws<BenchFormatException>(() => RunFile.Parse(Edit(Full, from, to)));
        Assert.Equal(line, e.Line);
        Assert.Equal(field, e.Field);
        Assert.Contains(reason, e.Reason);
    }

    [Fact]
    public void Missing_line_feed_truncation_and_trailing_records_are_rejected()
    {
        Assert.Equal(0, Assert.Throws<BenchFormatException>(() => RunFile.Parse(Full.TrimEnd('\n'))).Line);
        var truncated = string.Concat(Full.Split('\n').Take(9).Select(l => l + "\n"));
        Assert.Contains("ends before", Assert.Throws<BenchFormatException>(() => RunFile.Parse(truncated)).Reason);
        Assert.Equal(15, Assert.Throws<BenchFormatException>(() => RunFile.Parse(Full + "extra x=1\n")).Line);
    }

    [Theory]
    [InlineData("1", 1.0)]
    [InlineData("-2.5", -2.5)]
    [InlineData("+.5", 0.5)]
    [InlineData("1.", 1.0)]
    [InlineData("1e3", 1000.0)]
    [InlineData("2.5E-1", 0.25)]
    [InlineData("0.000020567667626491158", 0.000020567667626491157)]
    public void Numbers_follow_Rusts_syntax(string text, double value) => Assert.Equal(value, Syntax.Number(text));

    [Theory]
    [InlineData("")]
    [InlineData(".")]
    [InlineData("e5")]
    [InlineData("1e")]
    [InlineData("1e+")]
    [InlineData("inf")]
    [InlineData("NaN")]
    [InlineData("1e400")]
    [InlineData(" 1")]
    [InlineData("1_000")]
    [InlineData("0x10")]
    [InlineData("١")]
    public void Non_numbers_and_non_finite_numbers_are_rejected(string text) => Assert.Null(Syntax.Number(text));

    [Fact]
    public void Only_a_bare_none_is_absent_and_a_quoted_none_is_text()
    {
        var quoted = RunFile.Parse(Edit(Full, "noisy=none", "noisy=\"none\""));
        Assert.Equal("none", quoted.Run.Noisy);
        Assert.Null(RunFile.Parse(Full).Run.Noisy);
        // A quoted "none" is not an absent number either.
        var e = Assert.Throws<BenchFormatException>(() => RunFile.Parse(Edit(Full, "p99_low=none", "p99_low=\"none\"")));
        Assert.Equal("bench.p99_low", e.Field);
    }

    [Theory]
    [InlineData("median_low")]
    [InlineData("median_coverage")]
    [InlineData("p99_ns")]
    [InlineData("p99_high")]
    [InlineData("p999_ns")]
    public void A_refused_benchmark_has_no_optional_number(string key)
    {
        var line = Full.Split('\n').First(l => l.Contains("refused=\"", StringComparison.Ordinal));
        var bad = line.Replace($"{key}=none", $"{key}=1", StringComparison.Ordinal);
        Assert.NotEqual(line, bad);
        var e = Assert.Throws<BenchFormatException>(() => RunFile.Parse(Full.Replace(line, bad, StringComparison.Ordinal)));
        Assert.Equal("bench.refused", e.Field);
    }

    [Fact]
    public void Bytes_are_read_as_strict_UTF8_like_the_Rust_reader()
    {
        var good = Encoding.UTF8.GetBytes(Full);
        Assert.Equal(RunFile.Parse(Full).Run, RunFile.Parse(good).Run);
        // A byte order mark fails the header check, as in Rust.
        var bom = Assert.Throws<BenchFormatException>(() => RunFile.Parse([0xEF, 0xBB, 0xBF, .. good]));
        Assert.Equal(1, bom.Line);
        // Invalid UTF-8 is rejected, not replaced.
        var invalid = (byte[])good.Clone();
        invalid[Full.IndexOf("demo/a", StringComparison.Ordinal)] = 0xFF;
        Assert.Contains("UTF-8", Assert.Throws<BenchFormatException>(() => RunFile.Parse(invalid)).Message);
        Assert.Throws<BenchFormatException>(() => Accepts.Parse([0xEF, 0xBB, 0xBF, .. Encoding.UTF8.GetBytes(Accepts.Header + "\n")]));
    }

    [Fact]
    public void An_unpaired_surrogate_is_rejected()
    {
        Assert.Throws<BenchFormatException>(() => RecordSyntax.Parse("run=a\uD800b class=c name=n", "run", "class", "name"));
        Assert.Equal(["a\U0001F600", "c", "n"], RecordSyntax.Parse("run=a\U0001F600 class=c name=n", "run", "class", "name"));
    }

    [Fact]
    public void Damaged_input_is_rejected_with_the_format_exception_only()
    {
        // Every truncation and every single-byte change of a valid file either parses or throws BenchFormatException,
        // as the Rust parser's never-panics test checks.
        var good = Encoding.UTF8.GetBytes(Full);
        void Check(byte[] bytes)
        {
            try
            {
                RunFile.Parse(Encoding.UTF8.GetString(bytes));
            }
            catch (BenchFormatException)
            {
            }
        }
        for (var i = 0; i < good.Length; i++)
        {
            Check(good[..i]);
            foreach (var b in new byte[] { (byte)' ', (byte)'"', (byte)'\\', (byte)'=', (byte)'\n', (byte)'0', (byte)'x', 0x00, 0xff })
            {
                var d = (byte[])good.Clone();
                d[i] = b;
                Check(d);
            }
        }
    }
}
