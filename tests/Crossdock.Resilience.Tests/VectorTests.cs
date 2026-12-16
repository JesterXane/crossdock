using System.Globalization;

namespace Crossdock.Resilience.Tests;

/// <summary>
/// Rule 14 and decision 1: every shared vector file in arch/crates/arch-resilience/golden/resilience-vectors/v1/ (wiki
/// ARCH-Resilience-Policy-Format, "Shared vectors, format 1") is replayed through the C# <see cref="ResiliencePipeline"/>,
/// and every expected line must be emitted, in order, as the Rust replay (tests/vectors.rs) requires.
/// </summary>
public sealed class VectorTests
{
    private static readonly string[] StatusNames =
    [
        "OK", "CANCELLED", "UNKNOWN", "INVALID_ARGUMENT", "DEADLINE_EXCEEDED", "NOT_FOUND", "ALREADY_EXISTS",
        "PERMISSION_DENIED", "RESOURCE_EXHAUSTED", "FAILED_PRECONDITION", "ABORTED", "OUT_OF_RANGE", "UNIMPLEMENTED",
        "INTERNAL", "UNAVAILABLE", "DATA_LOSS", "UNAUTHENTICATED",
    ];

    private static string Dir => Repo.Path("arch", "crates", "arch-resilience", "golden", "resilience-vectors", "v1");

    private sealed record Step(int Line, string Text, List<string> Expected);

    private sealed record Vectors(string Policy, ulong Seed, List<Step> Steps);

    private static Vectors Parse(string name, string text)
    {
        var lines = text.Split('\n')
            .Select((l, i) => (Line: i + 1, Text: l))
            .Where(x => x.Text.Length > 0 && !x.Text.StartsWith('#'))
            .ToList();
        var i = 0;
        string Header(string key)
        {
            Assert.True(i < lines.Count, $"{name}: no '{key}' line");
            var (n, l) = lines[i++];
            Assert.True(l.StartsWith(key + ": ", StringComparison.Ordinal), $"{name}:{n}: expected '{key}: '");
            return l[(key.Length + 2)..];
        }
        Assert.Equal("1", Header("resilience-vectors"));
        var policy = Header("policy");
        var seed = ulong.Parse(Header("seed"), CultureInfo.InvariantCulture);
        var steps = new List<Step>();
        for (; i < lines.Count; i++)
        {
            var (n, l) = lines[i];
            if (l.StartsWith("  ", StringComparison.Ordinal))
            {
                Assert.True(steps.Count > 0, $"{name}:{n}: an expected line before any step");
                steps[^1].Expected.Add(l[2..]);
            }
            else
            {
                steps.Add(new Step(n, l, []));
            }
        }
        return new Vectors(policy, seed, steps);
    }

    private static string StatusName(uint s) => s < StatusNames.Length ? StatusNames[s] : s.ToString(CultureInfo.InvariantCulture);

    private static uint StatusNamed(string name)
    {
        var i = Array.IndexOf(StatusNames, name);
        Assert.True(i >= 0, $"status {name}");
        return (uint)i;
    }

    /// <summary>rpc/1's reading of a pushback value: a signed 32-bit decimal with no unnecessary leading zeros.</summary>
    private static Pushback ReadPushback(string v)
    {
        var digits = v.StartsWith('-') ? v[1..] : v;
        var canonical = digits.Length > 0 && digits.All(char.IsAsciiDigit) && (digits == "0" || digits[0] != '0')
            && !(v.StartsWith('-') && digits == "0");
        if (!canonical || !int.TryParse(v, NumberStyles.AllowLeadingSign, CultureInfo.InvariantCulture, out var n) || n < 0)
            return Pushback.DoNotRetry;
        return Pushback.Wait((uint)n);
    }

    private static string Line(Emit e, Dictionary<ulong, string> names) => e.Kind switch
    {
        EmitKind.Attempt => $"attempt {names[e.Call]} {e.N}",
        EmitKind.Queued => $"queued {names[e.Call]} {e.N}",
        EmitKind.Timeout => $"timeout {names[e.Call]} {e.N}",
        EmitKind.Wait => $"wait {names[e.Call]} {e.Ms}",
        EmitKind.Reject => $"reject {names[e.Call]} {ResilienceNames.Name(e.Reason)}",
        EmitKind.Done => $"done {names[e.Call]} {StatusName(e.Status)}{(e.BudgetExhausted ? " budget-exhausted" : "")}",
        _ => $"breaker {ResilienceNames.Name(e.State)}",
    };

    private static List<List<string>> Replay(string name, Vectors v)
    {
        var policy = VectorPolicies.Find(v.Policy) ?? throw new Xunit.Sdk.XunitException($"{name}: no policy {v.Policy}");
        var pipeline = new ResiliencePipeline(policy, v.Seed);
        var ids = new Dictionary<string, ulong>();
        var names = new Dictionary<ulong, string>();
        long last = 0;
        var output = new List<List<string>>();
        foreach (var step in v.Steps)
        {
            string At(string what) => $"{name}:{step.Line}: {what}: {step.Text}";
            var w = step.Text.Split(' ');
            Assert.True(long.TryParse(w[0], NumberStyles.None, CultureInfo.InvariantCulture, out var t), At("a time"));
            Assert.True(t >= last, At("time goes back"));
            last = t;
            ulong Id(string call) => ids.TryGetValue(call, out var id) ? id : throw new Xunit.Sdk.XunitException(At("unknown call"));
            switch (w.ElementAtOrDefault(1))
            {
                case "start":
                {
                    Assert.False(ids.ContainsKey(w[2]), At("call id used twice"));
                    var id = (ulong)ids.Count + 1;
                    ids[w[2]] = id;
                    names[id] = w[2];
                    long? deadline = null;
                    var stream = false;
                    for (var i = 3; i < w.Length;)
                    {
                        switch (w[i])
                        {
                            case "deadline":
                                deadline = long.Parse(w[i + 1], CultureInfo.InvariantCulture);
                                i += 2;
                                break;
                            case "stream":
                                stream = true;
                                i++;
                                break;
                            default:
                                throw new Xunit.Sdk.XunitException(At("unknown start option"));
                        }
                    }
                    pipeline.Start(id, t, deadline, stream);
                    break;
                }
                case "end":
                {
                    Pushback? pushback = w.Length switch
                    {
                        5 => null,
                        7 when w[5] == "pushback" => ReadPushback(w[6]),
                        _ => throw new Xunit.Sdk.XunitException(At("pushback")),
                    };
                    pipeline.End(Id(w[2]), int.Parse(w[3], CultureInfo.InvariantCulture), StatusNamed(w[4]), pushback, t);
                    break;
                }
                case "message":
                    pipeline.Message(Id(w[2]), int.Parse(w[3], CultureInfo.InvariantCulture), t);
                    break;
                case "cancel":
                    pipeline.Cancel(Id(w[2]), t);
                    break;
                case "tick":
                    pipeline.Advance(t);
                    break;
                default:
                    throw new Xunit.Sdk.XunitException(At("unknown event"));
            }
            output.Add(pipeline.Take().Select(e => Line(e, names)).ToList());
        }
        return output;
    }

    [Fact]
    public void Version_1_vectors_replay_exactly()
    {
        var files = Directory.GetFiles(Dir, "*.vectors").Order(StringComparer.Ordinal).ToList();
        Assert.True(files.Count >= 15, $"{files.Count} vector files");
        var lines = 0;
        foreach (var file in files)
        {
            var name = Path.GetFileNameWithoutExtension(file);
            var v = Parse(name, File.ReadAllText(file).Replace("\r\n", "\n", StringComparison.Ordinal));
            var got = Replay(name, v);
            foreach (var (step, emitted) in v.Steps.Zip(got))
            {
                Assert.True(step.Expected.SequenceEqual(emitted),
                    $"{name}:{step.Line}: {step.Text}\nexpected:\n  {string.Join("\n  ", step.Expected)}\ngot:\n  {string.Join("\n  ", emitted)}");
                lines += step.Expected.Count;
            }
        }
        Assert.True(lines >= 100, $"{lines} expected lines in all");
    }

    [Fact]
    public void The_generated_policies_are_the_catalogs()
    {
        Assert.Equal(["standard", "outbox-publish", "registry"], Policies.All.Select(p => p.Name));
        var s = Policies.Standard;
        Assert.Equal(1_000, s.AttemptTimeoutMs);
        Assert.Equal(new BulkheadStage(25, 0), s.Bulkhead);
        Assert.Equal(new RetryStage(3, 100, 1_000, 200), s.Retry);
        Assert.Equal(new BudgetStage(10, 10, 10), s.Budget);
        Assert.Null(Policies.OutboxPublish.Retry);
        Assert.Null(Policies.OutboxPublish.Budget);
        Assert.Same(Policies.OutboxPublish, Policies.Find("outbox-publish"));
        // ARCH 11 (JAM-678, decision 38): registry is standard without retry and budget, as outbox-publish is.
        Assert.Equal(1_000, Policies.Registry.AttemptTimeoutMs);
        Assert.Null(Policies.Registry.Retry);
        Assert.Null(Policies.Registry.Budget);
        Assert.Same(Policies.Registry, Policies.Find("registry"));
        Assert.Null(Policies.Find("nope"));
    }
}
