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

    // Linux: tty's answer, printed by echo ("tty=/dev/pts/N", or "tty=not a tty" through pipes; echo adds the line end,
    // because the uutils tty on Ubuntu 26.04 prints none), and stty size ("rows columns").
    // Windows: PowerShell reports whether its output is redirected and the console's size.
    private static string[] TerminalProbe() => OperatingSystem.IsWindows()
        ? ["powershell.exe -NoProfile -NonInteractive -Command \"'redirected=' + [Console]::IsOutputRedirected; 'size=' + [Console]::WindowHeight + 'x' + [Console]::WindowWidth\""]
        : ["sh -c \"echo tty=$(tty)\"", "stty size"];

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
            Assert.Matches(@"\ntty=/dev/pts/\d+\n", text);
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
        var output = OperatingSystem.IsWindows() ? "redirected=False" : "tty=/dev/pts/";
        int[] Where(string prefix) => lines.Select((line, index) => (line, index))
            .Where(l => l.line.StartsWith(prefix, StringComparison.Ordinal)).Select(l => l.index).ToArray();
        var commands = Where("$ " + probe[0][..3]);
        var outputs = Where(output);
        Assert.True(commands.Length == 2 && outputs.Length == 2, description);
        Assert.Equal(0, commands[0]);
        Assert.True(commands[0] < outputs[0] && outputs[0] < commands[1] && commands[1] < outputs[1], description);
    }

    [Fact]
    public async Task On_linux_every_byte_a_command_writes_just_before_it_exits_is_recorded()
    {
        if (!OperatingSystem.IsLinux())
            return; // The pty path; Windows' pseudoconsole is covered by the tests above.

        // printf writes "one\ntwo\n" at once; the terminal's output processing turns each "\n" into its own CR LF write,
        // and the command exits right after the last one.
        var (_, screen, events) = await RecordWithEvents(CaptureMode.PseudoTerminal, "printf \"one\\ntwo\\n\"");
        var output = string.Concat(events.Select(e => e.Text));
        var description = Describe(screen, events);

        Assert.True(output.Contains("one\r\ntwo\r\n", StringComparison.Ordinal), description);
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
    /// A pty master whose poll reports a hang-up, without input, while a last piece of output is still to be read.
    /// </summary>
    private sealed class HangUpBeforeLastOutput : IPtyMaster
    {
        private readonly Queue<(int Ready, PtyEvents Events, string? Data)> _script = new(
        [
            (1, PtyEvents.Input, "/dev/pts/1"),
            (PtyReader.Interrupted, PtyEvents.None, null),
            (1, PtyEvents.HangUp, "\r\n"),
            (1, PtyEvents.HangUp, null),
        ]);

        private string? _pending;

        public int Reads { get; private set; }

        public int Poll(int timeoutMs, out PtyEvents events)
        {
            var (ready, polled, data) = _script.Dequeue();
            events = polled;
            _pending = data;
            return ready;
        }

        public int Read(Span<byte> buffer)
        {
            Reads++;
            if (_pending is null)
                return 0; // EIO: everything has been read and no one holds the terminal side.
            var count = System.Text.Encoding.UTF8.GetBytes(_pending, buffer);
            _pending = null;
            return count;
        }
    }

    [Fact]
    public void A_hang_up_reported_before_the_last_output_does_not_lose_that_output()
    {
        var master = new HangUpBeforeLastOutput();
        var output = new System.Text.StringBuilder();

        PtyReader.ReadAll(master, exited: () => true, text => output.Append(text));

        Assert.Equal("/dev/pts/1\r\n", output.ToString());
        Assert.Equal(3, master.Reads);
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
