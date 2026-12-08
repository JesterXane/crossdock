using Crossdock.TermRecord.Recording;

namespace Crossdock.TermRecord.Tests;

public class TimelineTests
{
    private static readonly TimelineOptions Options = new() { MinFrameMs = 50, MaxIdleMs = 1000, FinalHoldMs = 3000 };

    private static TerminalRecording Record(params (long Time, string Text)[] events) =>
        TerminalRecording.FromEvents("t", 20, 3, events.Select(e => new OutputEvent(e.Time, e.Text)), Options);

    private static string FirstLine(Frame frame) => frame.Screen.Lines[0].Text.TrimEnd();

    [Fact]
    public void Each_visible_change_is_a_frame_lasting_until_the_next_one()
    {
        var recording = Record((100, "a"), (300, "b"), (600, "c"));

        Assert.Equal(["", "a", "ab", "abc"], recording.Frames.Select(FirstLine));
        Assert.Equal([0L, 100, 300, 600], recording.Frames.Select(f => f.StartMs));
        Assert.Equal([100L, 200, 300, 3000], recording.Frames.Select(f => f.DurationMs));
        Assert.Equal(3600, recording.DurationMs);
    }

    [Fact]
    public void Changes_closer_than_the_minimum_merge_into_one_frame_with_the_later_content()
    {
        var recording = Record((100, "a"), (120, "b"), (140, "c"), (400, "d"));

        Assert.Equal(["", "abc", "abcd"], recording.Frames.Select(FirstLine));
        Assert.Equal([0L, 100, 400], recording.Frames.Select(f => f.StartMs));
    }

    [Fact]
    public void Long_pauses_are_capped_and_the_last_frame_is_held()
    {
        var recording = Record((100, "a"), (60_100, "b"));

        Assert.Equal([100L, 1000, 3000], recording.Frames.Select(f => f.DurationMs));
        Assert.Equal(1100, recording.Frames[^1].StartMs);
    }

    [Fact]
    public void Output_that_changes_nothing_visible_adds_no_frame()
    {
        var recording = Record((100, "a"), (300, "\e[31m"), (500, "\e[0m"), (700, "b"));

        Assert.Equal(["", "a", "ab"], recording.Frames.Select(FirstLine));
        Assert.Equal(600, recording.Frames[2].StartMs - recording.Frames[1].StartMs);
    }

    [Fact]
    public void A_change_that_is_undone_within_the_minimum_leaves_no_duplicate_frame()
    {
        var recording = Record((100, "a"), (500, "b"), (520, "\b \b"));

        Assert.Equal(["", "a"], recording.Frames.Select(FirstLine).Distinct());
        Assert.DoesNotContain(recording.Frames.Zip(recording.Frames.Skip(1)), p => p.First.Screen.SameContent(p.Second.Screen));
    }

    [Fact]
    public void Events_out_of_time_order_are_refused()
    {
        Assert.Throws<ArgumentException>(() => Record((200, "a"), (100, "b")));
    }

    [Fact]
    public void Command_lines_split_on_spaces_and_keep_quoted_arguments_whole()
    {
        Assert.Equal(["dotnet", "test", "tests/A B", "--filter", "Name=\"x\""], CommandLine.Split("dotnet  test \"tests/A B\" --filter Name=\\\"x\\\""));
        Assert.Equal(["a", ""], CommandLine.Split("a \"\""));
        Assert.Throws<ArgumentException>(() => CommandLine.Split("a \"b"));
    }

    [Fact]
    public async Task The_recorder_types_the_command_then_records_its_output_in_time_order_with_colors_kept()
    {
        // The recorder runs this machine's dotnet host: "dotnet --version" prints one line.
        var recorder = new CommandRecorder(new RecorderOptions { Columns = 60, Rows = 6, TypeDelayMs = 10, PauseMs = 100 });
        var results = await recorder.RunAsync([$"\"{DotnetHost()}\" --version"]);

        Assert.Equal(0, Assert.Single(results).ExitCode);
        var events = recorder.Events;
        Assert.True(events.Zip(events.Skip(1)).All(p => p.First.TimeMs <= p.Second.TimeMs));
        var recording = TerminalRecording.FromEvents("t", 60, 6, events);
        var text = recording.LastScreen.PlainText;
        Assert.Contains("--version", text);
        Assert.Matches(@"\n\d+\.\d+\.\d+", text);
        Assert.True(recording.Frames.Count > 5, "typing the command adds frames");
    }

    [Fact]
    public async Task Replacements_rewrite_the_recorded_output_and_the_home_directory_becomes_a_tilde_by_default()
    {
        var recorder = new CommandRecorder(new RecorderOptions { TypeDelayMs = 0, PauseMs = 0, Replacements = [(".", "~")] });
        await recorder.RunAsync([$"\"{DotnetHost()}\" --version"]);
        var text = TerminalRecording.FromEvents("t", 100, 6, recorder.Events).LastScreen.PlainText;
        Assert.Matches(@"\n\d+~\d+~\d+", text);

        var home = Environment.GetFolderPath(Environment.SpecialFolder.UserProfile);
        Assert.Contains((home, "~"), RecorderOptions.HomeReplacements());
    }

    [Fact]
    public void A_replacement_also_matches_text_split_across_chunks_or_by_a_pseudoconsole_line_wrap()
    {
        // When the screen scrolls, Windows' pseudoconsole breaks a line that fills the row: it ends the row, moves the
        // cursor back to the row's last column and prints that column's character again (here "U"), then goes on.
        // The output also arrives in chunks that can split the text anywhere.
        const string home = @"C:\Users\Jane Doe";
        OutputEvent[] events =
        [
            new(0, "0123456789012345678 in C:\\U"),
            new(10, "\r\n\e[1;30HUsers\\Ja"),
            new(20, "ne Doe\\src\\a.cs\r\n"),
            new(30, "at C:\\Users\\Jane Doe\\b.cs"),
        ];

        var replaced = OutputReplacements.Apply(events, [(home, "~")], 30);

        Assert.Equal([0L, 10, 20, 30], replaced.Select(e => e.TimeMs));
        var text = string.Concat(replaced.Select(e => e.Text));
        Assert.DoesNotContain("Jane", text, StringComparison.Ordinal);
        var screen = TerminalRecording.FromEvents("t", 30, 4, replaced).LastScreen.PlainText;
        Assert.Equal("0123456789012345678 in ~\\src\\a\n.cs\nat ~\\b.cs\n", screen);
    }

    [Fact]
    public void After_a_replacement_the_pseudoconsole_line_wraps_leave_no_stray_characters()
    {
        // "C:\Users\Jane Doe\abcdef" as the pseudoconsole writes it on a 10-column screen that scrolls: each full row
        // ends with a break that reprints its last character (in color, for the second one).
        OutputEvent[] events =
        [
            new(0, "C:\\Users\\J\r\n\e[1;10HJane Doe\\a\e[32mb"),
            new(10, "\r\n\e[2;10H\e[32mbcdef\e[m"),
        ];

        var replaced = OutputReplacements.Apply(events, [(@"C:\Users\Jane Doe", "~")], 10);

        Assert.Equal(["~\\a\e[32mb\e[32m", "cdef\e[m"], replaced.Select(e => e.Text));
        Assert.Equal("~\\abcdef\n\n", TerminalRecording.FromEvents("t", 10, 3, replaced).LastScreen.PlainText);
    }

    [Fact]
    public void The_color_environment_asks_programs_to_keep_colors_and_drops_no_color()
    {
        var environment = new Dictionary<string, string> { ["NO_COLOR"] = "1" };
        CommandRecorder.ColorEnvironment(environment, 120, 40);

        Assert.Equal("1", environment["DOTNET_SYSTEM_CONSOLE_ALLOW_ANSI_COLOR_REDIRECTION"]);
        Assert.Equal("120", environment["COLUMNS"]);
        Assert.Equal("40", environment["LINES"]);
        Assert.False(environment.ContainsKey("NO_COLOR"));
    }

    private static string DotnetHost()
    {
        var host = Environment.GetEnvironmentVariable("DOTNET_HOST_PATH");
        if (!string.IsNullOrEmpty(host) && File.Exists(host))
            return host;
        var root = Path.GetFullPath(Path.Combine(System.Runtime.InteropServices.RuntimeEnvironment.GetRuntimeDirectory(), "..", "..", ".."));
        return Path.Combine(root, OperatingSystem.IsWindows() ? "dotnet.exe" : "dotnet");
    }
}
