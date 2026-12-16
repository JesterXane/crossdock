using System.Globalization;
using System.IO.Hashing;
using System.Text;

namespace Crossdock.Registry;

/// <summary>The registry digest (wiki ARCH-Registry-Format, "The digest"): XXH3-64, seed 0, over one canonical line
/// per record in id byte order.</summary>
public static class Digest
{
    /// <summary>A record's canonical line: <c>&lt;id&gt; &lt;incarnation&gt; &lt;revision&gt; &lt;effective
    /// status&gt;</c> and LF.</summary>
    public static string Line(Instance i) =>
        string.Create(CultureInfo.InvariantCulture, $"{i.Id} {i.Incarnation} {i.Revision} {i.Effective.Name()}\n");

    /// <summary>The digest of <paramref name="records"/>, which must be in id byte order.</summary>
    public static ulong Of(IEnumerable<Instance> records)
    {
        var text = new StringBuilder();
        foreach (var r in records)
            text.Append(Line(r));
        return XxHash3.HashToUInt64(Encoding.UTF8.GetBytes(text.ToString()), 0);
    }

    /// <summary>XXH3-64 with seed 0 of a text's UTF-8 bytes, as the node choice uses it.</summary>
    public static ulong Hash(string text) => XxHash3.HashToUInt64(Encoding.UTF8.GetBytes(text), 0);

    /// <summary><c>0x</c> and 16 lower-case hex digits.</summary>
    public static string Show(ulong d) => "0x" + d.ToString("x16", CultureInfo.InvariantCulture);
}
