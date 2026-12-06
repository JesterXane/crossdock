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
        var recorder = new CommandRecorder(new RecorderOptions
        {
            Columns = Columns,
            Rows = Rows,
            TypeDelayMs = 0,
            PauseMs = 0,
            Capture = capture,
        });
        var results = await recorder.RunAsync(commands);
        return (results, TerminalRecording.FromEvents("t", Columns, Rows, recorder.Events).LastScreen);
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
        var (_, screen) = await Record(CaptureMode.PseudoTerminal, [probe[0], probe[0]]);

        // Two runs: both command lines and both outputs are on the screen, in order (a pseudoconsole that cleared the
        // screen, or started at the top, would have overwritten the first).
        var lines = screen.PlainText.Split('\n');
        var output = OperatingSystem.IsWindows() ? "redirected=False" : "/dev/pts/";
        int[] Where(string prefix) => lines.Select((line, index) => (line, index))
            .Where(l => l.line.StartsWith(prefix, StringComparison.Ordinal)).Select(l => l.index).ToArray();
        var commands = Where("$ " + probe[0][..3]);
        var outputs = Where(output);
        Assert.True(commands.Length == 2 && outputs.Length == 2, screen.PlainText);
        Assert.Equal(0, commands[0]);
        Assert.True(commands[0] < outputs[0] && outputs[0] < commands[1] && commands[1] < outputs[1], screen.PlainText);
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
