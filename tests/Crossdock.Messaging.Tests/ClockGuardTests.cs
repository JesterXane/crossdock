using System.Text.RegularExpressions;

namespace Crossdock.Messaging.Tests;

/// <summary>
/// MSG 7: every time decision of the broker goes through the app's <see cref="TimeProvider"/>, so a simulated clock drives
/// the whole broker. This guard fails the build when broker source (src/Modules/Crossdock.Messaging) reads the real clock
/// directly. MSG 9: the same holds for the outbox and inbox (src/Crossdock.Eventing), whose ids are UUIDv7s from
/// <c>UuidV7.New(time)</c>; no file there may name the real clock or create a UUIDv7 itself.
/// </summary>
public sealed partial class ClockGuardTests
{
    /// <summary>The only file that may name the real clock: the module's composition root registers it as the default provider.</summary>
    private const string CompositionRoot = "MessagingModule.cs";

    /// <summary>The only file that may call Guid.CreateVersion7: the broker's id generator, which passes it the TimeProvider's time.</summary>
    private const string IdGenerator = "BrokerIds.cs";

    [Fact]
    public void Broker_source_reads_no_clock_but_the_TimeProvider()
    {
        var root = Path.Combine(FindRepoRoot(), "src", "Modules", "Crossdock.Messaging");
        var files = Directory.EnumerateFiles(root, "*.cs", SearchOption.AllDirectories)
            .Where(f => !IsBuildOutput(root, f))
            .ToList();
        Assert.NotEmpty(files);

        var violations = files
            .SelectMany(f => Scan(File.ReadAllText(f), Path.GetFileName(f) == CompositionRoot, Path.GetFileName(f) == IdGenerator)
                .Select(v => $"{Path.GetRelativePath(root, f)}:{v.Line}: {v.What}"))
            .ToList();

        Assert.True(violations.Count == 0, "Broker source reads the real clock:" + Environment.NewLine + string.Join(Environment.NewLine, violations));
    }

    [Fact]
    public void Outbox_and_inbox_source_reads_no_clock_but_the_TimeProvider()
    {
        var root = Path.Combine(FindRepoRoot(), "src", "Crossdock.Eventing");
        var files = Directory.EnumerateFiles(root, "*.cs", SearchOption.AllDirectories)
            .Where(f => !IsBuildOutput(root, f))
            .ToList();
        Assert.NotEmpty(files);

        var violations = files
            .SelectMany(f => Scan(File.ReadAllText(f), compositionRoot: false).Select(v => $"{Path.GetRelativePath(root, f)}:{v.Line}: {v.What}"))
            .ToList();

        Assert.True(violations.Count == 0, "Outbox and inbox source reads the real clock:" + Environment.NewLine + string.Join(Environment.NewLine, violations));
    }

    [Theory]
    [InlineData("var now = DateTime.UtcNow;", "DateTime.UtcNow")]
    [InlineData("var now = DateTime.Now;", "DateTime.Now")]
    [InlineData("var today = DateTime.Today;", "DateTime.Today")]
    [InlineData("var now = DateTimeOffset.UtcNow;", "DateTimeOffset.UtcNow")]
    [InlineData("var now = DateTimeOffset.Now;", "DateTimeOffset.Now")]
    [InlineData("var watch = Stopwatch.StartNew();", "Stopwatch")]
    [InlineData("var t = Environment.TickCount64;", "Environment.TickCount")]
    [InlineData("Thread.Sleep(5);", "Thread.Sleep")]
    [InlineData("var timer = new System.Threading.Timer(_ => { });", "System.Threading.Timer")]
    [InlineData("var timer = new Timer(_ => Flush(), null, 1, 1);", "new Timer(")]
    [InlineData("await Task.Delay(10);", "Task.Delay without a TimeProvider")]
    [InlineData("await Task.Delay(TimeSpan.FromSeconds(1), cancellationToken);", "Task.Delay without a TimeProvider")]
    [InlineData("using var timer = new PeriodicTimer(TimeSpan.FromSeconds(1));", "PeriodicTimer without a TimeProvider")]
    [InlineData("var cts = new CancellationTokenSource(TimeSpan.FromSeconds(1));", "CancellationTokenSource without a TimeProvider")]
    [InlineData("cts.CancelAfter(1000);", "CancelAfter")]
    [InlineData("var clock = TimeProvider.System;", "TimeProvider.System")]
    [InlineData("var id = Guid.CreateVersion7();", "Guid.CreateVersion7 outside BrokerIds")]
    [InlineData("var id = Guid.CreateVersion7(time.GetUtcNow());", "Guid.CreateVersion7 outside BrokerIds")]
    [InlineData("var id = Guid.NewGuid();", "Guid.NewGuid")]
    [InlineData("var id = UuidV7.New();", "UuidV7.New without a TimeProvider")]
    public void The_guard_catches_each_real_clock_read(string line, string expected)
    {
        var found = Scan(line, compositionRoot: false);
        Assert.Contains(found, v => v.What == expected);
    }

    [Theory]
    [InlineData("var now = time.GetUtcNow();")]
    [InlineData("await Task.Delay(remaining, time, cancellationToken);")]
    [InlineData("await Task.Delay(TimeSpan.FromSeconds(1), _time);")]
    [InlineData("using var timer = new PeriodicTimer(Interval, time);")]
    [InlineData("var timer = _time.CreateTimer(_ => Flush(), null, due, period);")]
    [InlineData("// DateTime.UtcNow is not read here")]
    [InlineData("/// <summary>Never Thread.Sleep.</summary>")]
    [InlineData("var at = DateTime.SpecifyKind(row.CreatedAt, DateTimeKind.Utc);")]
    [InlineData("var expires = DateTimeOffset.FromUnixTimeMilliseconds(ms);")]
    [InlineData("var id = BrokerIds.New(time);")]
    [InlineData("var id = UuidV7.New(time);")]
    public void The_guard_allows_the_TimeProvider_and_comments(string line) =>
        Assert.Empty(Scan(line, compositionRoot: false));

    [Fact]
    public void Only_the_composition_root_may_register_the_real_clock() =>
        Assert.Empty(Scan("services.TryAddSingleton(TimeProvider.System);", compositionRoot: true));

    [Fact]
    public void Only_the_id_generator_may_create_a_UUIDv7_and_only_from_a_given_time()
    {
        Assert.Empty(Scan("Guid.CreateVersion7(DateTimeOffset.FromUnixTimeMilliseconds(ms))", compositionRoot: false, idGenerator: true));
        Assert.Contains(Scan("Guid.CreateVersion7()", compositionRoot: false, idGenerator: true), v => v.What == "Guid.CreateVersion7 without a time");
    }

    internal readonly record struct Violation(int Line, string What);

    /// <summary>Every direct real-clock read in <paramref name="source"/>, by line; comments are ignored.</summary>
    internal static IReadOnlyList<Violation> Scan(string source, bool compositionRoot, bool idGenerator = false)
    {
        var code = StripComments(source);
        var violations = new List<Violation>();
        var lines = code.Split('\n');
        for (var i = 0; i < lines.Length; i++)
        {
            var line = lines[i];
            foreach (var (pattern, what) in Forbidden)
            {
                if (pattern.IsMatch(line))
                    violations.Add(new Violation(i + 1, what));
            }

            if (!compositionRoot && line.Contains("TimeProvider.System", StringComparison.Ordinal))
                violations.Add(new Violation(i + 1, "TimeProvider.System"));
            if (!idGenerator && line.Contains("Guid.CreateVersion7(", StringComparison.Ordinal))
                violations.Add(new Violation(i + 1, "Guid.CreateVersion7 outside BrokerIds"));
        }

        // A UUIDv7 carries a time: it must come from the TimeProvider (no argument means the real clock).
        CheckCalls(code, "Guid.CreateVersion7(", minArguments: 1, "Guid.CreateVersion7 without a time", violations);
        CheckCalls(code, "UuidV7.New(", minArguments: 1, "UuidV7.New without a TimeProvider", violations);

        // Calls whose argument list must include a TimeProvider: they may span lines, so they are checked on the whole text.
        CheckCalls(code, "Task.Delay(", minArguments: 2, "Task.Delay without a TimeProvider", violations);
        CheckCalls(code, "new PeriodicTimer(", minArguments: 2, "PeriodicTimer without a TimeProvider", violations);
        CheckCalls(code, "new CancellationTokenSource(", minArguments: 2, "CancellationTokenSource without a TimeProvider", violations, allowEmpty: true);
        return violations;
    }

    private static readonly (Regex Pattern, string What)[] Forbidden =
    [
        (DateTimeUtcNow(), "DateTime.UtcNow"),
        (DateTimeNow(), "DateTime.Now"),
        (DateTimeToday(), "DateTime.Today"),
        (DateTimeOffsetUtcNow(), "DateTimeOffset.UtcNow"),
        (DateTimeOffsetNow(), "DateTimeOffset.Now"),
        (StopwatchUse(), "Stopwatch"),
        (TickCount(), "Environment.TickCount"),
        (ThreadSleep(), "Thread.Sleep"),
        (ThreadingTimer(), "System.Threading.Timer"),
        (NewTimer(), "new Timer("),
        (CancelAfter(), "CancelAfter"),
        (NewGuid(), "Guid.NewGuid"),
    ];

    /// <summary>
    /// Flags each call to <paramref name="call"/> with fewer than <paramref name="minArguments"/> top-level arguments, or
    /// whose second argument is a cancellation token rather than a time provider.
    /// </summary>
    private static void CheckCalls(string code, string call, int minArguments, string what, List<Violation> violations, bool allowEmpty = false)
    {
        var at = 0;
        while ((at = code.IndexOf(call, at, StringComparison.Ordinal)) >= 0)
        {
            var open = at + call.Length - 1;
            var arguments = SplitArguments(code, open);
            var ok = (allowEmpty && arguments.Count == 0)
                || (arguments.Count >= minArguments
                    && (minArguments < 2 || (!arguments[1].Contains("ancellation", StringComparison.Ordinal) && !arguments[1].Contains("Token", StringComparison.Ordinal))));
            if (!ok)
                violations.Add(new Violation(code.AsSpan(0, at).Count('\n') + 1, what));
            at = open + 1;
        }
    }

    private static List<string> SplitArguments(string code, int open)
    {
        var arguments = new List<string>();
        var depth = 0;
        var start = open + 1;
        for (var i = open; i < code.Length; i++)
        {
            var c = code[i];
            if (c is '(' or '[' or '{')
            {
                depth++;
            }
            else if (c is ')' or ']' or '}')
            {
                depth--;
                if (depth == 0)
                {
                    var last = code[start..i].Trim();
                    if (last.Length > 0 || arguments.Count > 0)
                        arguments.Add(last);
                    return arguments;
                }
            }
            else if (c == ',' && depth == 1)
            {
                arguments.Add(code[start..i].Trim());
                start = i + 1;
            }
        }

        return arguments;
    }

    /// <summary>Blanks out // and /* */ comments, keeping line breaks so line numbers stay right.</summary>
    private static string StripComments(string source)
    {
        var chars = source.ToCharArray();
        var inString = false;
        for (var i = 0; i < chars.Length; i++)
        {
            if (inString)
            {
                if (chars[i] == '\\')
                    i++;
                else if (chars[i] == '"')
                    inString = false;
                continue;
            }

            if (chars[i] == '"')
            {
                inString = true;
            }
            else if (chars[i] == '/' && i + 1 < chars.Length && chars[i + 1] == '/')
            {
                while (i < chars.Length && chars[i] != '\n')
                    chars[i++] = ' ';
            }
            else if (chars[i] == '/' && i + 1 < chars.Length && chars[i + 1] == '*')
            {
                while (i < chars.Length && !(chars[i] == '*' && i + 1 < chars.Length && chars[i + 1] == '/'))
                {
                    if (chars[i] != '\n')
                        chars[i] = ' ';
                    i++;
                }

                if (i + 1 < chars.Length)
                    chars[i] = chars[i + 1] = ' ';
                i++;
            }
        }

        return new string(chars);
    }

    private static bool IsBuildOutput(string root, string file)
    {
        var relative = Path.GetRelativePath(root, file).Replace('\\', '/');
        return relative.StartsWith("bin/", StringComparison.Ordinal) || relative.StartsWith("obj/", StringComparison.Ordinal);
    }

    private static string FindRepoRoot()
    {
        var dir = new DirectoryInfo(AppContext.BaseDirectory);
        while (dir is not null && !File.Exists(Path.Combine(dir.FullName, "Crossdock.slnx")))
            dir = dir.Parent;
        return dir?.FullName ?? throw new InvalidOperationException("Crossdock.slnx not found.");
    }

    [GeneratedRegex(@"\bDateTime\.UtcNow\b")]
    private static partial Regex DateTimeUtcNow();

    [GeneratedRegex(@"\bDateTime\.Now\b")]
    private static partial Regex DateTimeNow();

    [GeneratedRegex(@"\bDateTime\.Today\b")]
    private static partial Regex DateTimeToday();

    [GeneratedRegex(@"\bDateTimeOffset\.UtcNow\b")]
    private static partial Regex DateTimeOffsetUtcNow();

    [GeneratedRegex(@"\bDateTimeOffset\.Now\b")]
    private static partial Regex DateTimeOffsetNow();

    [GeneratedRegex(@"\bStopwatch\b")]
    private static partial Regex StopwatchUse();

    [GeneratedRegex(@"\bEnvironment\.TickCount")]
    private static partial Regex TickCount();

    [GeneratedRegex(@"\bThread\.Sleep\b")]
    private static partial Regex ThreadSleep();

    [GeneratedRegex(@"\bSystem\.Threading\.Timer\b")]
    private static partial Regex ThreadingTimer();

    [GeneratedRegex(@"\bnew\s+Timer\s*\(")]
    private static partial Regex NewTimer();

    [GeneratedRegex(@"\.CancelAfter\s*\(")]
    private static partial Regex CancelAfter();

    [GeneratedRegex(@"\bGuid\.NewGuid\s*\(")]
    private static partial Regex NewGuid();
}
