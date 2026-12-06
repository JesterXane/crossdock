using System.Globalization;
using System.Text;
using Crossdock.Messaging.Broker;
using Crossdock.Messaging.Topics;
using static Crossdock.Messaging.Demo.Narrator;

namespace Crossdock.Messaging.Demo;

/// <summary>
/// Draws a topic's partitions: a strip of the hash space cut into the active partitions' ranges, then one row per active
/// partition (range, a bar of its message count, the count), then the sealed partitions with their final end offsets.
/// Partitions get short names: P0..P7 for the first ones in hash order, a child of a split adds a letter (P3a, P3b), and a
/// child of a merge is M0, M1, ... in the order merges happen.
/// </summary>
internal sealed class PartitionView(Narrator narrator, TopicLog topic)
{
    private const int StripWidth = 96;
    private const int BarWidth = 40;
    private readonly Dictionary<Guid, string> _names = [];
    private int _merged;

    public string Name(Guid id)
    {
        if (_names.TryGetValue(id, out var name))
            return name;
        var layout = topic.Layout;
        var partition = layout.Find(id) ?? throw new InvalidOperationException($"Unknown partition {id}.");
        if (partition.Parents.Count == 0)
        {
            var roots = layout.Partitions.Where(p => p.Parents.Count == 0).OrderBy(p => p.Range.Start).ToList();
            name = $"P{roots.FindIndex(p => p.Id == id)}";
        }
        else if (partition.Parents.Count == 1)
        {
            var siblings = layout.ChildrenOf(partition.Parents[0]).Select(c => layout.Find(c)!).OrderBy(p => p.Range.Start).ToList();
            name = Name(partition.Parents[0]) + (char)('a' + siblings.FindIndex(p => p.Id == id));
        }
        else
        {
            name = $"M{_merged++}";
        }

        _names[id] = name;
        return name;
    }

    /// <summary>The first four hex digits of a hash, enough to tell the demo's ranges apart.</summary>
    public static string Hex(ulong hash) => (hash >> 48).ToString("X4", CultureInfo.InvariantCulture);

    public static string Range(HashRange range) => $"{Hex(range.Start)}-{Hex(range.End)}";

    public IReadOnlyList<string> Lines(bool showSealed = true)
    {
        var n = narrator;
        var layout = topic.Layout;
        var active = layout.Active;
        var counts = active.ToDictionary(p => p.Id, p => topic.Handle(p.Id)?.Log?.LogEndOffset ?? 0);
        var max = Math.Max(1, counts.Values.DefaultIfEmpty(0).Max());
        var lines = new List<string>
        {
            $"{n.Dim("hash space")} {n.Dim("0000")}{new string(' ', StripWidth - 8)}{n.Dim("FFFF")}",
            $"{new string(' ', 11)}{Strip(active)}",
            "",
            n.Dim($"{"partition",-10} {"hash range",-10} {"messages",-BarWidth} {"count",9}"),
        };

        foreach (var partition in active)
        {
            var count = counts[partition.Id];
            var filled = (int)Math.Round((double)count / max * BarWidth);
            lines.Add($"{n.Cyan(Name(partition.Id).PadRight(10))} {Range(partition.Range),-10} {n.Paint("32", new string('#', filled))}{n.Dim(new string('.', BarWidth - filled))} {N(count),9}");
        }

        var sealedPartitions = layout.Partitions.Where(p => !p.IsActive).OrderBy(p => p.CreatedAt).ThenBy(p => p.Range.Start).ToList();
        if (showSealed && sealedPartitions.Count > 0)
        {
            lines.Add("");
            var cells = sealedPartitions.Select(p => $"{Name(p.Id)} {n.Dim("end")} {N(p.Seal!.EndOffset)}").ToList();
            lines.Add($"{n.Yellow("sealed")}  " + string.Join("   ", cells.Take(6)));
            for (var i = 6; i < cells.Count; i += 6)
                lines.Add("        " + string.Join("   ", cells.Skip(i).Take(6)));
        }

        return lines;
    }

    /// <summary>The hash space as one strip: each active partition a run of columns as wide as its share, in alternating colors.</summary>
    private string Strip(IReadOnlyList<PartitionInfo> active)
    {
        var text = new StringBuilder();
        var used = 0;
        for (var i = 0; i < active.Count; i++)
        {
            var end = i == active.Count - 1
                ? StripWidth
                : (int)Math.Round((double)(active[i].Range.End >> 11) / (ulong.MaxValue >> 11) * StripWidth);
            var width = Math.Max(1, end - used);
            var label = Name(active[i].Id);
            var cell = label.Length <= width ? label.PadLeft((width + label.Length) / 2).PadRight(width) : new string(' ', width);
            text.Append(narrator.Color ? narrator.Paint(i % 2 == 0 ? "1;97;44" : "1;30;46", cell) : (i == 0 ? "|" : "") + cell[..Math.Max(0, width - 1)] + "|");
            used += width;
        }

        return text.ToString();
    }

    /// <summary>The lineage as a tree: each first-generation partition, and under it the partitions made from it.</summary>
    public IReadOnlyList<string> LineageTree()
    {
        var n = narrator;
        var layout = topic.Layout;
        var lines = new List<string>();
        var shown = new HashSet<Guid>();

        void Walk(PartitionInfo partition, string indent, bool last, bool root)
        {
            var branch = root ? "" : last ? "`-- " : "|-- ";
            var state = partition.Seal is { } seal
                ? n.Yellow($"sealed at end offset {N(seal.EndOffset)}")
                : n.Green($"active, {N(topic.Handle(partition.Id)?.Log?.LogEndOffset ?? 0)} messages");
            var parents = partition.Parents.Count > 1 ? n.Dim($"  (merge of {string.Join(" + ", partition.Parents.Select(id => layout.Find(id)!).OrderBy(p => p.Range.Start).Select(p => Name(p.Id)))})") : "";
            var repeat = !shown.Add(partition.Id);
            lines.Add($"{indent}{branch}{n.Cyan(Name(partition.Id))} [{Range(partition.Range)}] {(repeat ? n.Dim("(shown above)") : state)}{parents}");
            if (repeat)
                return;
            var children = layout.ChildrenOf(partition.Id).Select(c => layout.Find(c)!).OrderBy(c => c.Range.Start).ToList();
            var childIndent = root ? indent : indent + (last ? "    " : "|   ");
            for (var i = 0; i < children.Count; i++)
                Walk(children[i], childIndent + (root ? "" : ""), i == children.Count - 1, root: false);
        }

        foreach (var root in layout.Partitions.Where(p => p.Parents.Count == 0).OrderBy(p => p.Range.Start))
            Walk(root, "", true, root: true);
        return lines;
    }
}
