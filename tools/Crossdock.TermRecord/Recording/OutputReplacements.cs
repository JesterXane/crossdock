using System.Text;
using System.Text.RegularExpressions;

namespace Crossdock.TermRecord.Recording;

/// <summary>
/// Applies the recorder's text replacements (by default, the home directory becomes "~") to the recorded output.
/// </summary>
/// <remarks>
/// <para>
/// The replacements run over the whole output, not chunk by chunk, because a program's output arrives in chunks that can
/// split the text anywhere. A match that spans several chunks is replaced in the chunk where it starts and removed from
/// the others, so each chunk keeps its time.
/// </para>
/// <para>
/// Text can also be split by a line wrap. When the screen scrolls, Windows' pseudoconsole breaks a line that fills the
/// row: it writes a line break, moves the cursor back to the row's last column and prints that column's character
/// again, then goes on (seen as <c>C:\U</c>, <c>\r\n</c>, <c>ESC[9;140H</c>, <c>Users\…</c>). The screen shows the
/// same as if the line had simply gone on and wrapped, so before replacing, each such break is removed: the text is
/// joined again and wraps where its new length puts it. Color changes (SGR sequences) in the break are kept.
/// </para>
/// </remarks>
internal static class OutputReplacements
{
    private const string Sgr = @"(?:\e\[[0-9;]*m)*";

    public static IReadOnlyList<OutputEvent> Apply(IReadOnlyList<OutputEvent> events, IReadOnlyList<(string From, string To)> replacements, int columns)
    {
        if (replacements.Count == 0)
            return events;

        var wrapBreak = new Regex($@"(?<c>[^\e\r\n])(?<a>{Sgr})\r?\n\e\[[0-9]+;{columns}H(?<b>{Sgr})\k<c>", RegexOptions.CultureInvariant);
        var result = Replace(events, wrapBreak, m => m.Groups["c"].Value + m.Groups["a"].Value + m.Groups["b"].Value);
        foreach (var (from, to) in replacements)
        {
            if (from.Length > 0)
                result = Replace(result, new Regex(Regex.Escape(from), RegexOptions.IgnoreCase | RegexOptions.CultureInvariant), _ => to);
        }

        return result;
    }

    /// <summary>
    /// Replaces each match of <paramref name="pattern"/> in the events' joined text. The replacement goes in the event
    /// where the match starts; the rest of the match, in that event and later ones, is dropped. Every event keeps its time.
    /// </summary>
    private static IReadOnlyList<OutputEvent> Replace(IReadOnlyList<OutputEvent> events, Regex pattern, Func<Match, string> replacement)
    {
        var all = string.Concat(events.Select(e => e.Text));
        var matches = pattern.Matches(all);
        if (matches.Count == 0)
            return events;

        var result = new List<OutputEvent>(events.Count);
        var start = 0;
        var next = 0;
        foreach (var e in events)
        {
            var end = start + e.Text.Length;
            var text = new StringBuilder();
            var position = start;
            while (position < end)
            {
                if (next < matches.Count && matches[next].Index + matches[next].Length <= position)
                {
                    next++;
                    continue;
                }

                var match = next < matches.Count ? matches[next] : null;
                if (match is null || match.Index >= end)
                {
                    text.Append(all, position, end - position);
                    break;
                }

                if (match.Index > position)
                {
                    text.Append(all, position, match.Index - position);
                    position = match.Index;
                }

                if (match.Index == position)
                    text.Append(replacement(match));
                position = Math.Min(end, match.Index + match.Length);
            }

            result.Add(e with { Text = text.ToString() });
            start = end;
        }

        return result;
    }
}
