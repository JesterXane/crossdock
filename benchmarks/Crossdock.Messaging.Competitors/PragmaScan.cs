using System.Text;

namespace Crossdock.Messaging.Competitors;

/// <summary>
/// Searches the competitors' assemblies (and their SQLite-related dependencies) for SQL that sets journal_mode or
/// synchronous: the string literals of a .NET assembly are UTF-16, other text is UTF-8.
/// </summary>
internal static class PragmaScan
{
    private static readonly string[] Prefixes = ["Wolverine", "Weasel", "JasperFx", "MassTransit", "Paramore", "Crossdock"];
    private static readonly string[] Needles = ["synchronous", "journal_mode", "PRAGMA"];

    public static void Run()
    {
        foreach (var file in Directory.GetFiles(AppContext.BaseDirectory, "*.dll").Where(f => Prefixes.Any(p => Path.GetFileName(f).StartsWith(p, StringComparison.Ordinal))).Order())
        {
            var bytes = File.ReadAllBytes(file);
            var hits = new SortedSet<string>(StringComparer.Ordinal);
            foreach (var needle in Needles)
            {
                foreach (var encoding in new Encoding[] { Encoding.Unicode, Encoding.UTF8 })
                {
                    var pattern = encoding.GetBytes(needle);
                    for (var at = bytes.AsSpan().IndexOf(pattern); at >= 0;)
                    {
                        var width = encoding == Encoding.Unicode ? 2 : 1;
                        var from = Math.Max(0, at - 40 * width);
                        var to = Math.Min(bytes.Length, at + (needle.Length + 40) * width);
                        var context = encoding.GetString(bytes, from - (from % width), to - from - ((to - from) % width));
                        hits.Add(new string(context.Select(c => char.IsControl(c) ? ' ' : c).ToArray()).Trim());
                        var next = bytes.AsSpan(at + pattern.Length).IndexOf(pattern);
                        at = next < 0 ? -1 : at + pattern.Length + next;
                    }
                }
            }

            Console.WriteLine($"{Path.GetFileName(file)}: {(hits.Count == 0 ? "no journal_mode / synchronous / PRAGMA text" : "")}");
            foreach (var hit in hits)
                Console.WriteLine($"    {hit}");
        }
    }
}
