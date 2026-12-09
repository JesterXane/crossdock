using System.Text;

namespace Crossdock.BenchFormat;

/// <summary>One decision on a flagged benchmark of one run: <c>accepted</c> or <c>not-a-regression</c>.</summary>
public sealed record Accept(string Run, string Name, string Ticket, string Decision);

/// <summary>A machine class's accepts ledger, <c>bench-accepts/1</c> (wiki CrossDB-Bench-Result-Format,
/// "Accepts ledger"): read, appended to and written back byte for byte as the Rust writer would.</summary>
public sealed record Accepts(IReadOnlyList<Accept> Entries)
{
    public const string Header = "crossdb-bench-accepts 1";
    public const string Accepted = "accepted";
    public const string NotARegression = "not-a-regression";

    private static readonly string[] Keys = ["run", "name", "ticket", "decision"];

    public static Accepts Empty { get; } = new([]);

    /// <summary>Parses a file's bytes as strict UTF-8 (see <see cref="RunFile.Parse(byte[])"/>).</summary>
    public static Accepts Parse(byte[] bytes) => Parse(Syntax.Decode(bytes));

    public static Accepts Parse(string text)
    {
        var entries = new List<Accept>();
        foreach (var (number, line) in Syntax.Lines(text, Header))
        {
            var f = new Fields(Syntax.Tokenize(number, line), "accept", Keys);
            entries.Add(new Accept(f.Text(0), f.Text(1), f.Text(2), f.OneOf(3, Accepted, NotARegression)));
        }
        return new Accepts(entries);
    }

    public string Write()
    {
        var sb = new StringBuilder(Header).Append('\n');
        foreach (var a in Entries)
        {
            if (a.Decision is not (Accepted or NotARegression))
                throw new ArgumentException($"decision \"{a.Decision}\" is not {Accepted} or {NotARegression}");
            sb.Append("accept run=").Append(Syntax.Text(a.Run))
                .Append(" name=").Append(Syntax.Text(a.Name))
                .Append(" ticket=").Append(Syntax.Text(a.Ticket))
                .Append(" decision=").Append(a.Decision).Append('\n');
        }
        return sb.ToString();
    }

    /// <summary>The latest decision recorded for <paramref name="name"/> in run <paramref name="run"/>, if any.</summary>
    public string? Decision(string run, string name) =>
        Entries.LastOrDefault(a => a.Run == run && a.Name == name)?.Decision;

    public Accepts Append(Accept entry) => new([.. Entries, entry]);
}
