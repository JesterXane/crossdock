using System.Globalization;

namespace Crossdock.Registry.Tests;

/// <summary>
/// Rule 14 and decisions 8 and 40: every shared vector file in arch/crates/arch-registry/golden/registry-vectors/v1/
/// (wiki ARCH-Registry-Format, "Shared vectors, format 1") is replayed through the C# <see cref="Cache"/>. The C# twin
/// has no node: each fetch's expected lines hold the node's answer, which is fed to the cache, and every client line
/// (<c>c&lt;k&gt; …</c>) must be produced, in order. Every other line is skipped.
/// </summary>
public sealed class VectorTests
{
    private const string Host = "127.0.0.1";

    private static string Dir => Repo.Path("arch", "crates", "arch-registry", "golden", "registry-vectors", "v1");

    private sealed record Step(int Line, string Text, List<string> Expected);

    private static List<string> Names() =>
        [.. Directory.GetFiles(Dir, "*.vectors").Select(f => Path.GetFileName(f)).Order(StringComparer.Ordinal)];

    public static TheoryData<string> Files() => new(Names());

    private static List<Step> Parse(string name, string text)
    {
        var lines = text.Split('\n')
            .Select((l, i) => (Line: i + 1, Text: l))
            .Where(x => x.Text.Length > 0 && !x.Text.StartsWith('#'))
            .ToList();
        Assert.True(lines.Count > 0 && lines[0].Text == "registry-vectors: 1", $"{name}: no 'registry-vectors: 1' line");
        var steps = new List<Step>();
        foreach (var (n, l) in lines.Skip(1))
        {
            if (l.StartsWith("  ", StringComparison.Ordinal))
            {
                if (steps.Count > 0)
                    steps[^1].Expected.Add(l[2..]);
            }
            else if (char.IsAsciiDigit(l[0]))
            {
                steps.Add(new Step(n, l, []));
            }
            else
            {
                // A header line (nodes, seed) or a timing: only the nodes use them.
                Assert.Empty(steps);
            }
        }
        return steps;
    }

    /// <summary>The full id of a short id: <c>a</c> is <c>a@127.0.0.1:1</c>, <c>a:2</c> is <c>a@127.0.0.1:2</c>.</summary>
    internal static string FullId(string s)
    {
        var colon = s.IndexOf(':', StringComparison.Ordinal);
        return colon < 0 ? $"{s}@{Host}:1" : $"{s[..colon]}@{Host}:{s[(colon + 1)..]}";
    }

    internal static string ShortId(string id)
    {
        var prefix = $"@{Host}:";
        var at = id.IndexOf(prefix, StringComparison.Ordinal);
        if (at < 0)
            return id;
        var port = id[(at + prefix.Length)..];
        return port == "1" ? id[..at] : $"{id[..at]}:{port}";
    }

    private static ulong Num(string s) => ulong.Parse(s, NumberStyles.None, CultureInfo.InvariantCulture);

    /// <summary>A <c>record</c> line's fields after <c>record </c>, as a record.</summary>
    internal static Instance ReadRecord(string fields)
    {
        var w = fields.Split(' ');
        Assert.True(w.Length is 4 or 8, $"a record line has 4 or 8 fields: {fields}");
        var id = FullId(w[0]);
        var at = id.IndexOf('@', StringComparison.Ordinal);
        Override? o = w.Length == 8 ? new Override(w[5] == "on", Num(w[6]), (uint)Num(w[7])) : null;
        return new Instance(id, id[..at], id[(at + 1)..], "default", "default", "1", Uuid.Vector(Num(w[1])), Num(w[2]),
            InstanceStatusNames.FromName(w[3]) ?? throw new FormatException(w[3]), o);
    }

    private static void View(string client, Cache cache, List<string> output)
    {
        foreach (var i in cache.Records)
            output.Add($"{client} view {ShortId(i.Id)} {i.Effective.Name()}");
        output.Add($"{client} digest {Digest.Show(cache.Digest())}");
    }

    /// <summary>A node's answer to one fetch: its records, removed ids and digest, or its error.</summary>
    private static (List<Instance> Records, List<string> Removed, ulong? Digest) Answer(Queue<string> answers)
    {
        var records = new List<Instance>();
        var removed = new List<string>();
        while (answers.TryDequeue(out var a))
        {
            var rest = a[(a.IndexOf(' ', StringComparison.Ordinal) + 1)..];
            if (rest.StartsWith("record ", StringComparison.Ordinal))
                records.Add(ReadRecord(rest["record ".Length..]));
            else if (rest.StartsWith("removed ", StringComparison.Ordinal))
                removed.Add(FullId(rest["removed ".Length..]));
            else if (rest.StartsWith("digest 0x", StringComparison.Ordinal))
                return (records, removed, ulong.Parse(rest["digest 0x".Length..], NumberStyles.HexNumber, CultureInfo.InvariantCulture));
            else if (rest.StartsWith("error ", StringComparison.Ordinal))
                return (records, removed, null);
        }
        throw new InvalidOperationException("a fetch's answer has no digest or error line");
    }

    private static bool IsClient(string line) => line.Length > 1 && line[0] == 'c' && char.IsAsciiDigit(line[1]);

    private static bool IsAnswer(string line)
    {
        if (line.Length < 2 || line[0] != 'n' || !char.IsAsciiDigit(line[1]))
            return false;
        var rest = line[(line.IndexOf(' ', StringComparison.Ordinal) + 1)..];
        return rest.StartsWith("record ", StringComparison.Ordinal) || rest.StartsWith("removed ", StringComparison.Ordinal)
            || rest.StartsWith("digest ", StringComparison.Ordinal) || rest.StartsWith("error ", StringComparison.Ordinal);
    }

    [Theory]
    [MemberData(nameof(Files))]
    public void Every_client_line_is_produced(string file)
    {
        var steps = Parse(file, File.ReadAllText(Path.Combine(Dir, file)));
        var clients = new Dictionary<string, Cache>(StringComparer.Ordinal);
        foreach (var s in steps)
        {
            var w = s.Text.Split(' ');
            if (w.Length < 3 || !IsClient(w[1]))
                continue;
            var c = w[1];
            if (!clients.TryGetValue(c, out var cache))
                clients[c] = cache = new Cache();
            var output = new List<string>();
            var answers = new Queue<string>(s.Expected.Where(IsAnswer));
            switch (w[2])
            {
                case "fetch-full":
                    Full(c, cache, answers, output);
                    break;
                case "fetch-delta":
                    var (records, removed, digest) = Answer(answers);
                    if (digest is not { } d)
                        break;
                    if (cache.Apply(records, removed, d) == Applied.Matches)
                    {
                        View(c, cache, output);
                    }
                    else
                    {
                        output.Add($"{c} mismatch");
                        Full(c, cache, answers, output);
                    }
                    break;
                case "pick":
                    output.Add($"{c} picked {(cache.Pick(w[3]) is { } i ? ShortId(i.Id) : "none")}");
                    break;
                default:
                    Assert.Fail($"{file}:{s.Line}: an unknown client step {w[2]}");
                    break;
            }
            Assert.True(answers.Count == 0, $"{file}:{s.Line}: answer lines left over");
            Assert.Equal(s.Expected.Where(IsClient).ToList(), output);
        }
    }

    private static void Full(string c, Cache cache, Queue<string> answers, List<string> output)
    {
        var (records, _, digest) = Answer(answers);
        if (digest is null)
            return;
        cache.Replace(records);
        View(c, cache, output);
    }

    [Fact]
    public void The_digests_match_the_wiki()
    {
        Assert.Equal(0x2d06800538d394c2UL, Digest.Of([]));
        var a = ReadRecord("a 1 1 UP");
        var c = ReadRecord("c 1 1 UP");
        Assert.Equal("a@127.0.0.1:1 00000000-0000-7000-8000-000000000001 1 UP\n", Digest.Line(a));
        Assert.Equal(0x3429a8f70cca5879UL, Digest.Of([a, c]));
    }

    [Fact]
    public void Every_golden_file_is_replayed_and_has_client_lines()
    {
        var files = Names();
        Assert.True(files.Count >= 11, $"{files.Count} vector files");
        var clientLines = files.Sum(f => File.ReadAllLines(Path.Combine(Dir, f)).Count(l => l.StartsWith("  c", StringComparison.Ordinal)));
        Assert.True(clientLines >= 30, $"{clientLines} client lines in all");
    }
}
