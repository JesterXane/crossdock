using System.Text;
using Crossdock.TermRecord.Terminal;

namespace Crossdock.TermRecord.Tests;

public class AnsiParserTests
{
    private sealed class Log : IAnsiHandler
    {
        public List<string> Events { get; } = [];

        public void Print(Rune rune) => Events.Add($"print {rune}");

        public void Execute(char control) => Events.Add($"exec {(int)control}");

        public void Csi(char privateMarker, IReadOnlyList<int> parameters, string intermediates, char final) =>
            Events.Add($"csi {(privateMarker == '\0' ? "" : privateMarker.ToString())}{string.Join(';', parameters)}{intermediates}{final}");

        public void Escape(string intermediates, char final) => Events.Add($"esc {intermediates}{final}");

        public void OperatingSystemCommand(string text) => Events.Add($"osc {text}");
    }

    private static List<string> Parse(params string[] chunks)
    {
        var log = new Log();
        var parser = new AnsiParser(log);
        foreach (var chunk in chunks)
            parser.Feed(chunk);
        return log.Events;
    }

    [Fact]
    public void Text_controls_and_a_color_sequence_are_told_apart()
    {
        Assert.Equal(["print a", "csi 1;31m", "print b", "exec 13", "exec 10"], Parse("a\e[1;31mb\r\n"));
    }

    [Fact]
    public void Empty_parameters_are_minus_one_and_private_markers_are_kept()
    {
        Assert.Equal(["csi ;5;H", "csi ?25l", "csi m"], Parse("\e[;5;H", "\e[?25l", "\e[m").Select(e => e.Replace("-1", "", StringComparison.Ordinal)).ToList());
        Assert.Equal(["csi -1;5H"], Parse("\e[;5H"));
    }

    [Fact]
    public void A_sequence_split_across_chunks_anywhere_is_parsed_once()
    {
        const string text = "x\e[38;5;196mred\e]0;title\aend";
        var whole = Parse(text);
        for (var split = 1; split < text.Length; split++)
            Assert.Equal(whole, Parse(text[..split], text[split..]));
        Assert.Contains("csi 38;5;196m", whole);
        Assert.Contains("osc 0;title", whole);
    }

    [Fact]
    public void A_surrogate_pair_split_across_chunks_prints_one_character()
    {
        const string text = "\U0001F680"; // a character outside the basic plane
        Assert.Equal([$"print {text}"], Parse(text[..1], text[1..]));
    }

    [Fact]
    public void Osc_ends_with_bel_or_st_and_other_strings_are_ignored()
    {
        Assert.Equal(["osc 8;;https://example.com", "print a", "osc 2;t", "print b", "print c"],
            Parse("\e]8;;https://example.com\e\\a\e]2;t\ab\eP1$r ignored \e\\c"));
    }

    [Fact]
    public void Escape_sequences_with_intermediates_and_cancel_are_handled()
    {
        Assert.Equal(["esc (B", "esc 7", "print a"], Parse("\e(B\e7\e[12\u0018a"));
    }
}
