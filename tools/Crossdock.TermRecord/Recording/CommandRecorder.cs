using System.Diagnostics;
using System.Text;
using Crossdock.TermRecord.Terminal;

namespace Crossdock.TermRecord.Recording;

/// <summary>How commands are recorded.</summary>
internal sealed record RecorderOptions
{
    public int Columns { get; init; } = 100;

    public int Rows { get; init; } = 30;

    /// <summary>The delay between typed characters of the shown command line.</summary>
    public int TypeDelayMs { get; init; } = 40;

    /// <summary>The pause after a command is typed and before it runs, and after it ends.</summary>
    public int PauseMs { get; init; } = 600;

    /// <summary>The prompt drawn before each command (may contain escape sequences).</summary>
    public string Prompt { get; init; } = "\e[1;32m$\e[0m ";

    /// <summary>The working directory of the commands; the current directory when null.</summary>
    public string? WorkingDirectory { get; init; }

    /// <summary>
    /// Text replaced in the recorded output, in order: by default the user's home directory becomes "~", so recordings
    /// published with the project do not show local account names.
    /// </summary>
    public IReadOnlyList<(string From, string To)> Replacements { get; init; } = HomeReplacements();

    /// <summary>How output is captured: by default through a pseudo-terminal where there is one, through pipes otherwise.</summary>
    public CaptureMode Capture { get; init; } = CaptureMode.Auto;

    public static IReadOnlyList<(string From, string To)> HomeReplacements()
    {
        var home = Environment.GetFolderPath(Environment.SpecialFolder.UserProfile);
        if (string.IsNullOrEmpty(home))
            return [];
        var forward = home.Replace('\\', '/');
        return forward == home ? [(home, "~")] : [(home, "~"), (forward, "~")];
    }
}

/// <summary>A command's exit code, and how its output was captured.</summary>
internal sealed record CommandResult(string CommandLine, int ExitCode, CaptureKind Capture);

/// <summary>
/// Runs commands one after another and records their output with its timing, as a terminal would show it: a prompt, the
/// command typed out, then everything the process writes to standard output and standard error, interleaved in the order
/// it arrives.
/// </summary>
/// <remarks>
/// <para>
/// Commands run directly (no shell). By default each runs in a pseudo-terminal of the recording's size (Windows: ConPTY;
/// Linux: a pty), so it sees a real terminal and keeps its colors; see <see cref="CapturedProcess"/>. A live copy of
/// the screen answers what a program asks the terminal (the cursor position, for example). Where there is no supported
/// pseudo-terminal, output goes through pipes, and since programs usually stop coloring output that is not a terminal,
/// the recorder also sets the variables that ask them to keep it: DOTNET_SYSTEM_CONSOLE_ALLOW_ANSI_COLOR_REDIRECTION
/// (.NET's Console colors), FORCE_COLOR and CLICOLOR_FORCE (common conventions), TERM, and COLUMNS and LINES for the
/// screen size. Through pipes, a program that only colors a real terminal is recorded without colors.
/// </para>
/// <para>
/// Time is the real time each chunk of output arrived, measured from the start of the recording. The typed command line
/// is synthetic: its characters are placed <see cref="RecorderOptions.TypeDelayMs"/> apart, and the process starts after it.
/// </para>
/// </remarks>
internal sealed class CommandRecorder(RecorderOptions options)
{
    private readonly List<OutputEvent> _events = [];
    private readonly Lock _lock = new();
    private readonly Screen _live = new(options.Columns, options.Rows);
    private readonly List<string> _pendingReplies = [];
    private CapturedProcess? _input;
    private long _clockOffsetMs;

    /// <summary>The recorded output, with <see cref="RecorderOptions.Replacements"/> applied.</summary>
    public IReadOnlyList<OutputEvent> Events => OutputReplacements.Apply(_events, options.Replacements, options.Columns);

    public async Task<IReadOnlyList<CommandResult>> RunAsync(IReadOnlyList<string> commandLines, CancellationToken cancellationToken = default)
    {
        var results = new List<CommandResult>();
        foreach (var commandLine in commandLines)
        {
            var arguments = CommandLine.Split(commandLine);
            if (arguments.Count == 0)
                throw new ArgumentException("A command is empty.", nameof(commandLines));

            Type(commandLine);
            results.Add(await RunProcessAsync(commandLine, arguments, cancellationToken));
            _clockOffsetMs += options.PauseMs;
        }

        Add(_clockOffsetMs, options.Prompt);
        return results;
    }

    private void Type(string commandLine)
    {
        Add(_clockOffsetMs, options.Prompt);
        _clockOffsetMs += options.PauseMs;
        foreach (var rune in commandLine.EnumerateRunes())
        {
            _clockOffsetMs += options.TypeDelayMs;
            Add(_clockOffsetMs, rune.ToString());
        }

        _clockOffsetMs += options.PauseMs;
        Add(_clockOffsetMs, "\n");
    }

    private async Task<CommandResult> RunProcessAsync(string commandLine, IReadOnlyList<string> arguments, CancellationToken cancellationToken)
    {
        var environment = new Dictionary<string, string>(OperatingSystem.IsWindows() ? StringComparer.OrdinalIgnoreCase : StringComparer.Ordinal);
        foreach (System.Collections.DictionaryEntry entry in Environment.GetEnvironmentVariables())
            environment[(string)entry.Key] = (string?)entry.Value ?? "";
        ColorEnvironment(environment, options.Columns, options.Rows);
        var launch = new ProcessLaunch(arguments, options.WorkingDirectory ?? Environment.CurrentDirectory, environment,
            options.Columns, options.Rows);

        var stopwatch = Stopwatch.StartNew();
        var offset = _clockOffsetMs;
        _live.Reply = Reply;
        using var process = CapturedProcess.Start(launch, options.Capture, text => Add(offset + stopwatch.ElapsedMilliseconds, text));
        lock (_lock)
        {
            // A query can arrive before Start returns (a pseudoconsole asks for the cursor position at once).
            _input = process;
            foreach (var reply in _pendingReplies)
                process.WriteInput(reply);
            _pendingReplies.Clear();
        }

        try
        {
            var exitCode = await process.Completion.WaitAsync(cancellationToken);
            _clockOffsetMs = offset + stopwatch.ElapsedMilliseconds;
            return new CommandResult(commandLine, exitCode, process.Kind);
        }
        catch (OperationCanceledException)
        {
            process.Kill();
            throw;
        }
        finally
        {
            lock (_lock)
                _input = null;
        }
    }

    /// <summary>Sends the live screen's answer to the running command (called with the lock held).</summary>
    private void Reply(string text)
    {
        if (_input is { } process)
            process.WriteInput(text);
        else
            _pendingReplies.Add(text);
    }

    /// <summary>The variables that ask a program writing to a pipe to keep its colors, and the screen size.</summary>
    internal static void ColorEnvironment(IDictionary<string, string> environment, int columns, int rows)
    {
        environment["DOTNET_SYSTEM_CONSOLE_ALLOW_ANSI_COLOR_REDIRECTION"] = "1";
        environment["FORCE_COLOR"] = "1";
        environment["CLICOLOR_FORCE"] = "1";
        environment["TERM"] = "xterm-256color";
        environment["COLUMNS"] = columns.ToString(System.Globalization.CultureInfo.InvariantCulture);
        environment["LINES"] = rows.ToString(System.Globalization.CultureInfo.InvariantCulture);
        environment.Remove("NO_COLOR");
    }

    private async Task PumpAsync(Stream stream, Stopwatch stopwatch, long offset, CancellationToken cancellationToken)
    {
        var decoder = Encoding.UTF8.GetDecoder();
        var bytes = new byte[8192];
        var chars = new char[Encoding.UTF8.GetMaxCharCount(bytes.Length)];
        int read;
        while ((read = await stream.ReadAsync(bytes, cancellationToken)) > 0)
        {
            var count = decoder.GetChars(bytes, 0, read, chars, 0, flush: false);
            if (count > 0)
                Add(offset + stopwatch.ElapsedMilliseconds, new string(chars, 0, count));
        }

        var rest = decoder.GetChars([], 0, 0, chars, 0, flush: true);
        if (rest > 0)
            Add(offset + stopwatch.ElapsedMilliseconds, new string(chars, 0, rest));
    }

    private void Add(long timeMs, string text)
    {
        lock (_lock)
        {
            // The live screen sees the output as the program wrote it, so its answers to the program's queries (such as
            // the cursor position) match what the program expects.
            _live.Write(text);
        }

        lock (_lock)
        {
            // Two pipes are read at once; keep the event list in time order.
            var time = _events.Count > 0 ? Math.Max(timeMs, _events[^1].TimeMs) : timeMs;
            _events.Add(new OutputEvent(time, text));
        }
    }
}

/// <summary>Splits a command line into arguments: spaces separate them, double quotes group them, \" is a quote.</summary>
internal static class CommandLine
{
    public static IReadOnlyList<string> Split(string commandLine)
    {
        var arguments = new List<string>();
        var current = new StringBuilder();
        var quoted = false;
        var any = false;
        for (var i = 0; i < commandLine.Length; i++)
        {
            var c = commandLine[i];
            if (c == '\\' && i + 1 < commandLine.Length && commandLine[i + 1] == '"')
            {
                current.Append('"');
                any = true;
                i++;
            }
            else if (c == '"')
            {
                quoted = !quoted;
                any = true;
            }
            else if (char.IsWhiteSpace(c) && !quoted)
            {
                if (any)
                    arguments.Add(current.ToString());
                current.Clear();
                any = false;
            }
            else
            {
                current.Append(c);
                any = true;
            }
        }

        if (quoted)
            throw new ArgumentException($"Unclosed quote in: {commandLine}", nameof(commandLine));
        if (any)
            arguments.Add(current.ToString());
        return arguments;
    }
}
