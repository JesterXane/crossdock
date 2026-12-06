using Crossdock.TermRecord.Terminal;

namespace Crossdock.TermRecord.Tests;

public class ScreenTests
{
    private static ScreenSnapshot Show(int columns, int rows, string text)
    {
        var screen = new Screen(columns, rows);
        screen.Write(text);
        return screen.Snapshot();
    }

    private static string[] Lines(ScreenSnapshot snapshot) => snapshot.Lines.Select(l => l.Text.TrimEnd()).ToArray();

    [Fact]
    public void Line_feed_also_returns_the_carriage_and_carriage_return_overwrites()
    {
        Assert.Equal(["one", "two", "", ""], Lines(Show(10, 4, "one\ntwo")));
        Assert.Equal(["done 100%", "", "", ""], Lines(Show(20, 4, "load 1%\rdone 100%")));
        Assert.Equal(["done 100%0%", "", "", ""], Lines(Show(20, 4, "loading 10%\rdone 100%"))); // CR does not erase
        Assert.Equal(["progress 3", "", "", ""], Lines(Show(20, 4, "progress 1\rprogress 2\e[K\rprogress 3")));
    }

    [Fact]
    public void Long_lines_wrap_and_the_screen_scrolls()
    {
        var snapshot = Show(5, 3, "abcdefgh\n1\n2\n3");
        Assert.Equal(["1", "2", "3"], Lines(snapshot));
        Assert.Equal(["abcde", "fgh", "next"], Lines(Show(5, 3, "abcdefgh\nnext")));
    }

    [Fact]
    public void A_line_that_exactly_fills_the_width_does_not_add_an_empty_line()
    {
        Assert.Equal(["abcde", "x", ""], Lines(Show(5, 3, "abcde\nx")));
    }

    [Fact]
    public void Sgr_sets_16_256_and_rgb_colors_and_attributes_and_reset_clears_them()
    {
        var snapshot = Show(30, 1, "\e[1;31mR\e[0m \e[38;5;208mO\e[48;2;1;2;3mB\e[7mI\e[mN");
        var runs = snapshot.Lines[0].Runs;
        Assert.Equal(new CellStyle(TerminalColor.Indexed(1), TerminalColor.Default, TextAttributes.Bold), runs[0].Style);
        Assert.Equal("R", runs[0].Text);
        Assert.Equal(CellStyle.Plain, runs[1].Style);
        Assert.Equal(TerminalColor.Indexed(208), runs[2].Style.Foreground);
        Assert.Equal(TerminalColor.Rgb(1, 2, 3), runs[3].Style.Background);
        Assert.True(runs[4].Style.Attributes.HasFlag(TextAttributes.Inverse));
        Assert.Equal("N", runs[5].Text[..1]);
        Assert.Equal(CellStyle.Plain, runs[5].Style);
    }

    [Fact]
    public void Bright_colors_map_to_palette_entries_8_to_15()
    {
        var runs = Show(10, 1, "\e[92mG\e[103mY").Lines[0].Runs;
        Assert.Equal(TerminalColor.Indexed(10), runs[0].Style.Foreground);
        Assert.Equal(TerminalColor.Indexed(11), runs[1].Style.Background);
    }

    [Fact]
    public void Cursor_movement_and_erasing_edit_the_grid()
    {
        Assert.Equal(["aXc", "", ""], Lines(Show(10, 3, "abc\e[1;2HX")));
        Assert.Equal(["ab", "", ""], Lines(Show(10, 3, "abcdef\e[3G\e[K")));
        Assert.Equal(["", "", ""], Lines(Show(10, 3, "abc\ndef\e[2J")));
        Assert.Equal(["acd", "", ""], Lines(Show(10, 3, "abcd\e[1;2H\e[P")));
        Assert.Equal(["a bc", "", ""], Lines(Show(10, 3, "abc\e[1;2H\e[@")));
        Assert.Equal(["one", "three", ""], Lines(Show(10, 3, "one\ntwo\nthree\e[2;1H\e[M")));
        Assert.Equal(["top", "", "mid"], Lines(Show(10, 3, "top\nmid\e[2;1H\e[L")));
        Assert.Equal(["abx", "cd", ""], Lines(Show(10, 3, "ab\ncd\e[Ax")));
    }

    [Fact]
    public void Save_and_restore_cursor_and_hide_it()
    {
        var snapshot = Show(10, 3, "\e7abc\e8X\e[?25l");
        Assert.Equal("Xbc", snapshot.Lines[0].Text.TrimEnd());
        Assert.False(snapshot.CursorVisible);
        Assert.Equal((0, 1), (snapshot.CursorRow, snapshot.CursorColumn));
    }

    [Fact]
    public void Tabs_stop_every_8_columns_and_backspace_steps_back()
    {
        Assert.Equal("a       b", Show(20, 1, "a\tb").Lines[0].Text.TrimEnd());
        Assert.Equal("ac", Show(20, 1, "ab\bc").Lines[0].Text.TrimEnd());
    }

    [Fact]
    public void Lines_with_the_same_text_and_styles_are_equal()
    {
        var a = Show(10, 2, "\e[31mred\e[0m\nred");
        var b = Show(10, 2, "\e[31mred");
        Assert.Equal(a.Lines[0], b.Lines[0]);
        Assert.NotEqual(a.Lines[0], a.Lines[1]);
        Assert.True(a.SameContent(Show(10, 2, "\e[31mred\e[0m\nred")));
        Assert.False(a.SameContent(b));
    }
}
