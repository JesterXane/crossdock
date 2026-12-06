using System.ComponentModel;
using Crossdock.TermRecord.Recording;
using Crossdock.TermRecord.Terminal;

namespace Crossdock.TermRecord.Tests;

/// <summary>
/// Pseudo-terminal capture, run for real on the operating system the tests run on: ConPTY on Windows, a pty on Linux
/// (CI). Each probe asks the command whether its output is a terminal, and how big that terminal is.
/// </summary>
public class PseudoTerminalTests
{
    private const int Columns = 90;
    private const int Rows = 25;

    // Linux: tty prints the terminal's device ("not a tty" through pipes); stty size prints "rows columns".
    // Windows: PowerShell reports whether its output is redirected and the console's size.
    private static string[] TerminalProbe() => OperatingSystem.IsWindows()
        ? ["powershell.exe -NoProfile -NonInteractive -Command \"'redirected=' + [Console]::IsOutputRedirected; 'size=' + [Console]::WindowHeight + 'x' + [Console]::WindowWidth\""]
        : ["tty", "stty size"];

    private static async Task<(IReadOnlyList<CommandResult> Results, ScreenSnapshot Screen)> Record(CaptureMode capture, params string[] commands)
    {
        var (results, screen, _) = await RecordWithEvents(capture, commands);
        return (results, screen);
    }

    /// <summary>The screen text, then every recorded event with its time and its text escaped: a failure shows both.</summary>
    private static string Describe(ScreenSnapshot screen, IReadOnlyList<OutputEvent> events) =>
        screen.PlainText + "\n--- events ---\n" + string.Join("\n", events.Select(e =>
            $"{e.TimeMs,6} {string.Concat(e.Text.Select(c => c < ' ' || c == '\\' ? $"\\x{(int)c:x2}" : c.ToString()))}"));

    private static async Task<(IReadOnlyList<CommandResult> Results, ScreenSnapshot Screen, IReadOnlyList<OutputEvent> Events)> RecordWithEvents(CaptureMode capture, params string[] commands)
    {
        var recorder = new CommandRecorder(new RecorderOptions
        {
            Columns = Columns,
            Rows = Rows,
            TypeDelayMs = 0,
            PauseMs = 0,
            Capture = capture,
        });
        var results = await recorder.RunAsync(commands);
        return (results, TerminalRecording.FromEvents("t", Columns, Rows, recorder.Events).LastScreen, recorder.Events);
    }

    [Fact]
    public void Windows_and_linux_have_a_supported_pseudo_terminal()
    {
        Assert.Equal(OperatingSystem.IsWindows() || OperatingSystem.IsLinux(), CapturedProcess.PseudoTerminalSupported);
    }

    [Fact]
    public async Task In_the_pseudo_terminal_a_command_sees_a_terminal_of_the_recording_size()
    {
        if (!CapturedProcess.PseudoTerminalSupported)
            return; // Only Windows and Linux have one (see the test above); CI runs on Linux.

        var (results, screen) = await Record(CaptureMode.PseudoTerminal, TerminalProbe());

        Assert.All(results, r => Assert.Equal(CaptureKind.PseudoTerminal, r.Capture));
        Assert.All(results, r => Assert.Equal(0, r.ExitCode));
        var text = screen.PlainText;
        if (OperatingSystem.IsWindows())
        {
            Assert.Contains("redirected=False", text);
            Assert.Contains($"size={Rows}x{Columns}", text);
        }
        else
        {
            Assert.Matches(@"\n/dev/pts/\d+", text);
            Assert.Contains($"\n{Rows} {Columns}", text);
        }
    }

    [Fact]
    public async Task The_output_continues_below_the_typed_command_and_keeps_earlier_lines()
    {
        if (!CapturedProcess.PseudoTerminalSupported)
            return; // Only Windows and Linux have one (see the test above); CI runs on Linux.

        var probe = TerminalProbe();
        var (_, screen, events) = await RecordWithEvents(CaptureMode.PseudoTerminal, [probe[0], probe[0]]);
        var description = Describe(screen, events);

        // Two runs: both command lines and both outputs are on the screen, in order (a pseudoconsole that cleared the
        // screen, or started at the top, would have overwritten the first).
        var lines = screen.PlainText.Split('\n');
        var output = OperatingSystem.IsWindows() ? "redirected=False" : "/dev/pts/";
        int[] Where(string prefix) => lines.Select((line, index) => (line, index))
            .Where(l => l.line.StartsWith(prefix, StringComparison.Ordinal)).Select(l => l.index).ToArray();
        var commands = Where("$ " + probe[0][..3]);
        var outputs = Where(output);
        Assert.True(commands.Length == 2 && outputs.Length == 2, description);
        Assert.Equal(0, commands[0]);
        Assert.True(commands[0] < outputs[0] && outputs[0] < commands[1] && commands[1] < outputs[1], description);
    }

    /// <summary>What tty writes, byte by byte, through a pipe and through the pty: shown when the Linux test fails.</summary>
    private static async Task<string> LinuxDiagnostics()
    {
        var (_, screen, events) = await RecordWithEvents(CaptureMode.PseudoTerminal,
            "sh -c \"tty | od -c\"", "sh -c \"tty; echo after\"", "sh -c \"readlink -f $(command -v tty); tty --version | head -1\"",
            "sh -c \"echo one; exec tty\"", "uname -r");
        return "\n--- diagnostics ---\n" + Describe(screen, events);
    }

    [Fact]
    public async Task On_linux_every_byte_a_command_writes_just_before_it_exits_is_recorded()
    {
        if (!OperatingSystem.IsLinux())
            return; // The pty path; Windows' pseudoconsole is covered by the tests above.

        // printf writes "one\ntwo\n" at once; the terminal's output processing turns each "\n" into its own CR LF write,
        // and the command exits right after the last one (the case Linux CI lost).
        var (_, screen, events) = await RecordWithEvents(CaptureMode.PseudoTerminal, "printf \"one\\ntwo\\n\"", "tty");
        var output = string.Concat(events.Select(e => e.Text));
        var description = Describe(screen, events) + await LinuxDiagnostics();

        Assert.True(output.Contains("one\r\ntwo\r\n", StringComparison.Ordinal), description);
        Assert.True(System.Text.RegularExpressions.Regex.IsMatch(output, @"/dev/pts/\d+\r\n"), description);
        Assert.True(screen.PlainText.Split('\n').Last(l => l.Length > 0) == "$", description);
    }

    [Fact]
    public async Task Colors_a_program_writes_to_the_terminal_are_recorded()
    {
        if (!CapturedProcess.PseudoTerminalSupported)
            return; // Only Windows and Linux have one (see the test above); CI runs on Linux.

        // Neither program is asked for colors: each colors because its output is a terminal.
        var command = OperatingSystem.IsWindows()
            ? "powershell.exe -NoProfile -NonInteractive -Command \"Write-Host -ForegroundColor Red colored\""
            : "ls -d --color=auto /";
        var (_, screen) = await Record(CaptureMode.PseudoTerminal, command);

        var expected = OperatingSystem.IsWindows() ? "colored" : "/";
        var run = screen.Lines.Skip(1).SelectMany(l => l.Runs).First(r => r.Text.Trim() == expected);
        Assert.NotEqual(TerminalColor.Default, run.Style.Foreground);
    }

    [Fact]
    public async Task Through_pipes_the_command_sees_redirected_output()
    {
        var (results, screen) = await Record(CaptureMode.Pipes, TerminalProbe()[0]);

        Assert.Equal(CaptureKind.Pipes, Assert.Single(results).Capture);
        Assert.Contains(OperatingSystem.IsWindows() ? "redirected=True" : "not a tty", screen.PlainText);
    }

    [Theory]
    [InlineData(false)]
    [InlineData(true)]
    public async Task A_program_that_does_not_exist_fails_to_start(bool pipes)
    {
        var capture = pipes ? CaptureMode.Pipes : CaptureMode.Auto;
        await Assert.ThrowsAsync<Win32Exception>(() => Record(capture, "crossdock-no-such-program-1f2e"));
    }

    /// <summary>
    /// A pty master modelled on what Linux CI showed. The command wrote "/dev/pts/1", then the CR LF its "\n" became, and
    /// exited at once. The CR LF reaches the master's read buffer only some polls later (the kernel pushes it from a
    /// worker). Once no one holds the terminal side, a read with nothing in the buffer is EIO, and output still on its way
    /// is lost.
    /// </summary>
    private sealed class LateLastOutput(int arrivesAfterPolls) : IPtyMaster
    {
        private readonly Queue<string> _readable = new(["/dev/pts/1"]);
        private string? _inFlight = "\r\n";
        private int _polls;

        public bool Released { get; private set; }

        public int ReadableWhenReleased { get; private set; } = -1;

        public void Release()
        {
            Released = true;
            ReadableWhenReleased = _readable.Count + (_inFlight is null ? 0 : 1);
        }

        public int Poll(int timeoutMs, out PtyEvents events)
        {
            if (++_polls > arrivesAfterPolls && _inFlight is not null && !Released)
            {
                _readable.Enqueue(_inFlight);
                _inFlight = null;
            }

            events = _readable.Count > 0 ? PtyEvents.Input : Released ? PtyEvents.HangUp : PtyEvents.None;
            return events == PtyEvents.None ? 0 : 1;
        }

        public int Read(Span<byte> buffer)
        {
            if (_readable.Count == 0)
                return 0; // EIO
            return System.Text.Encoding.UTF8.GetBytes(_readable.Dequeue(), buffer);
        }
    }

    [Theory]
    [InlineData(1)]
    [InlineData(3)]
    public void Output_still_on_its_way_when_the_command_exits_is_read_before_the_terminal_side_is_released(int arrivesAfterPolls)
    {
        var master = new LateLastOutput(arrivesAfterPolls);
        var output = new System.Text.StringBuilder();

        PtyReader.ReadAll(master, exited: () => true, master.Release, text => output.Append(text));

        Assert.Equal("/dev/pts/1\r\n", output.ToString());
        Assert.True(master.Released);
        Assert.Equal(0, master.ReadableWhenReleased);
    }

    [Fact]
    public void The_screen_answers_cursor_position_status_and_device_attribute_queries()
    {
        var replies = new List<string>();
        var screen = new Screen(10, 5) { Reply = replies.Add };

        screen.Write("\e[3;7H\e[6n\e[5n\e[c\e[0c\e[>c");

        Assert.Equal(["\e[3;7R", "\e[0n", "\e[?1;2c", "\e[?1;2c"], replies);
    }

    [Theory]
    [InlineData(new[] { "dotnet", "test" }, "dotnet test")]
    [InlineData(new[] { "C:\\Program Files\\dotnet\\dotnet.exe", "a b" }, "\"C:\\Program Files\\dotnet\\dotnet.exe\" \"a b\"")]
    [InlineData(new[] { "x", "" }, "x \"\"")]
    [InlineData(new[] { "x", "say \"hi\"" }, "x \"say \\\"hi\\\"\"")]
    [InlineData(new[] { "x", "dir\\ with\\" }, "x \"dir\\ with\\\\\"")]
    [InlineData(new[] { "x", "a\\\\\"b" }, "x \"a\\\\\\\\\\\"b\"")]
    [InlineData(new[] { "x", "plain\\path" }, "x plain\\path")]
    public void Windows_command_lines_quote_arguments_so_they_split_back_unchanged(string[] arguments, string expected)
    {
        Assert.Equal(expected, WindowsCommandLine.Join(arguments));
    }

    [Fact]
    public void A_windows_environment_block_is_sorted_by_name_and_ends_with_two_nuls()
    {
        var block = WindowsPseudoConsole.EnvironmentBlock(new Dictionary<string, string> { ["b"] = "2", ["A"] = "1", ["C"] = "" });

        Assert.Equal("A=1\0b=2\0C=\0\0", block);
    }
}
