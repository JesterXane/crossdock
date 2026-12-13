using System.Text;

namespace Crossdock.Rpc;

/// <summary>A W3C Trace Context <c>traceparent</c>, version 00 (https://www.w3.org/TR/trace-context/).</summary>
public sealed record TraceParent(byte[] TraceId, byte[] ParentId, byte Flags)
{
    /// <summary>
    /// Reads <c>00-&lt;32 hex&gt;-&lt;16 hex&gt;-&lt;2 hex&gt;</c>, lowercase, with the trace and parent IDs not all
    /// zero. Anything else is null: a malformed value is dropped as if absent, so a bad trace header never fails a call.
    /// </summary>
    public static TraceParent? Parse(string s)
    {
        if (s.Length != 55 || !s.StartsWith("00-", StringComparison.Ordinal) || s[35] != '-' || s[52] != '-')
        {
            return null;
        }

        var trace = WireText.ParseHex(s[3..35], lowerOnly: true);
        var parent = WireText.ParseHex(s[36..52], lowerOnly: true);
        var flags = WireText.ParseHex(s[53..55], lowerOnly: true);
        if (trace is null || parent is null || flags is null || trace.All(b => b == 0) || parent.All(b => b == 0))
        {
            return null;
        }

        return new TraceParent(trace, parent, flags[0]);
    }

    /// <summary>The header value.</summary>
    public string Text => $"00-{WireText.Hex(TraceId)}-{WireText.Hex(ParentId)}-{WireText.Hex([Flags])}";
}

/// <summary>RFC 9218's priority parameters (RFC 9218 §4): urgency 0 (most urgent) to 7, default 3; incremental, default false.</summary>
public readonly record struct RpcPriority(byte Urgency, bool Incremental)
{
    public static RpcPriority Default { get; } = new(3, false);

    /// <summary>
    /// Reads the <c>priority</c> field, an RFC 9651 Dictionary (RFC 9651 §4.2.2). Unknown parameters are ignored, as
    /// RFC 9218 §4 requires, and so is a <c>u</c> that is not an integer from 0 to 7 or an <c>i</c> that is not a
    /// boolean. A field that is not a valid Dictionary reads as the defaults.
    /// </summary>
    public static RpcPriority Parse(string s)
    {
        var p = Default;
        if (StructuredFields.Dictionary(s) is not { } members)
        {
            return p;
        }

        foreach (var (key, item) in members)
        {
            switch (key)
            {
                case "u" when item is StructuredFields.Integer { Value: >= 0 and <= 7 } n:
                    p = p with { Urgency = (byte)n.Value };
                    break;
                case "i" when item is StructuredFields.Boolean b:
                    p = p with { Incremental = b.Value };
                    break;
            }
        }

        return p;
    }

    /// <summary>The header value, or null for the defaults (which need no field).</summary>
    public string? Text => (Urgency, Incremental) switch
    {
        (3, false) => null,
        (var u, false) => $"u={u}",
        (3, true) => "i",
        (var u, true) => $"u={u}, i",
    };
}

/// <summary>
/// The metadata a call carries to its handler (wiki ARCH-RPC-Format, "Metadata"): <c>traceparent</c>,
/// <c>crossdock-identity</c> (opaque bytes until ARCH 19 and ARCH 20 define them), <c>idempotency-key</c> (for an
/// <c>@command</c> method; a client sets it from parameter 1, never from here) and <c>priority</c>.
/// </summary>
public sealed record RpcMetadata
{
    /// <summary>The largest <c>crossdock-identity</c> value, in bytes.</summary>
    public const int MaxIdentityBytes = 4096;

    public static RpcMetadata Empty { get; } = new();

    public TraceParent? TraceParent { get; init; }

    public byte[]? Identity { get; init; }

    public Guid? IdempotencyKey { get; init; }

    public RpcPriority Priority { get; init; } = RpcPriority.Default;

    /// <summary>
    /// Reads <c>idempotency-key</c>: an RFC 9651 String (RFC 9651 §3.3.3) holding a UUID in lowercase hyphenated form.
    /// Anything else is null, which the server treats as a missing key.
    /// </summary>
    public static Guid? ParseIdempotencyKey(string s)
    {
        if (StructuredFields.StringField(s) is not { } text || text.Any(char.IsAsciiLetterUpper))
        {
            return null;
        }

        return WireText.ParseUuid(text);
    }

    /// <summary>The <c>idempotency-key</c> value of <paramref name="key"/>: <c>"0192f8a0-…"</c>.</summary>
    public static string IdempotencyKeyText(Guid key) => $"\"{WireText.UuidText(key)}\"";

    /// <summary>Reads <c>crossdock-identity</c>; null when it is over <see cref="MaxIdentityBytes"/>.</summary>
    public static byte[]? ParseIdentity(byte[] value) => value.Length <= MaxIdentityBytes ? value : null;
}

/// <summary>
/// The parts of RFC 9651 (Structured Field Values) that the metadata fields use: parsing a Dictionary and a String
/// field, following the parsing algorithms of RFC 9651 §4.2; a port of Rust's <c>arch_wire::meta::sf</c>.
/// </summary>
internal static class StructuredFields
{
    internal abstract record Item;

    internal sealed record Integer(long Value) : Item;

    internal sealed record Boolean(bool Value) : Item;

    internal sealed record Other : Item;

    private static readonly Other OtherItem = new();

    /// <summary>
    /// Parses a Dictionary field (§4.2, §4.2.2): each key and its item (an inner list reads as an
    /// <see cref="Other"/>). A key that appears twice keeps its last value, as §4.2.2 says.
    /// </summary>
    public static List<(string Key, Item Value)>? Dictionary(string s)
    {
        var p = new Parser(s);
        var out_ = new List<(string, Item)>();
        p.Sp();
        while (p.I < s.Length)
        {
            if (p.Key() is not { } key)
            {
                return null;
            }

            Item member;
            if (p.Eat('='))
            {
                if (p.Peek() == '(')
                {
                    if (!p.InnerList())
                    {
                        return null;
                    }

                    member = OtherItem;
                }
                else
                {
                    if (p.Bare() is not { } b || !p.Params())
                    {
                        return null;
                    }

                    member = b;
                }
            }
            else
            {
                if (!p.Params())
                {
                    return null;
                }

                member = new Boolean(true);
            }

            out_.RemoveAll(m => m.Item1 == key);
            out_.Add((key, member));
            p.Ows();
            if (p.I == s.Length)
            {
                break;
            }

            if (!p.Eat(','))
            {
                return null;
            }

            p.Ows();
            if (p.I == s.Length)
            {
                return null; // a trailing comma
            }
        }

        return out_;
    }

    /// <summary>Parses an Item field whose bare item is a String, with no parameters.</summary>
    public static string? StringField(string s)
    {
        var p = new Parser(s);
        p.Sp();
        var v = p.String();
        p.Sp();
        return v is not null && p.I == s.Length ? v : null;
    }

    private static bool IsTChar(int c) =>
        c is >= 'a' and <= 'z' or >= 'A' and <= 'Z' or >= '0' and <= '9' || (c >= 0 && "!#$%&'*+-.^_`|~".Contains((char)c));

    private sealed class Parser(string s)
    {
        public int I;

        public int Peek() => I < s.Length ? s[I] : -1;

        public bool Eat(char c)
        {
            if (Peek() == c)
            {
                I++;
                return true;
            }

            return false;
        }

        public void Sp()
        {
            while (Peek() == ' ')
            {
                I++;
            }
        }

        public void Ows()
        {
            while (Peek() is ' ' or '\t')
            {
                I++;
            }
        }

        /// <summary>§4.2.3.3: lcalpha or <c>*</c>, then lcalpha, DIGIT, <c>_</c>, <c>-</c>, <c>.</c> or <c>*</c>.</summary>
        public string? Key()
        {
            var start = I;
            if (Peek() is not ((>= 'a' and <= 'z') or '*'))
            {
                return null;
            }

            I++;
            while (Peek() is (>= 'a' and <= 'z') or (>= '0' and <= '9') or '_' or '-' or '.' or '*')
            {
                I++;
            }

            return s[start..I];
        }

        /// <summary>§4.2.3.2: <c>;key[=value]</c>, repeated.</summary>
        public bool Params()
        {
            while (Eat(';'))
            {
                Sp();
                if (Key() is null)
                {
                    return false;
                }

                if (Eat('=') && Bare() is null)
                {
                    return false;
                }
            }

            return true;
        }

        /// <summary>§4.2.3.1.</summary>
        public Item? Bare()
        {
            switch (Peek())
            {
                case '-' or (>= '0' and <= '9'):
                    return Number();
                case '"':
                    return String() is null ? null : OtherItem;
                case '*' or (>= 'A' and <= 'Z') or (>= 'a' and <= 'z'):
                    I++;
                    while (IsTChar(Peek()) || Peek() is ':' or '/')
                    {
                        I++;
                    }

                    return OtherItem;
                case ':':
                    I++;
                    while (Peek() is (>= 'a' and <= 'z') or (>= 'A' and <= 'Z') or (>= '0' and <= '9') or '+' or '/' or '=')
                    {
                        I++;
                    }

                    return Eat(':') ? OtherItem : null;
                case '?':
                    I++;
                    var b = Peek() switch { '0' => (bool?)false, '1' => true, _ => null };
                    if (b is null)
                    {
                        return null;
                    }

                    I++;
                    return new Boolean(b.Value);
                case '@':
                    I++;
                    return Number() is Integer ? OtherItem : null;
                case '%':
                    I++;
                    return DisplayString() ? OtherItem : null;
                default:
                    return null;
            }
        }

        /// <summary>§4.2.4: at most 15 integer digits, or a decimal of at most 12 integer and 3 fraction digits.</summary>
        private Item? Number()
        {
            var neg = Eat('-');
            var start = I;
            var dot = -1;
            while (Peek() is var c && (c is >= '0' and <= '9' || (c == '.' && dot < 0)))
            {
                if (c == '.')
                {
                    dot = I;
                }

                I++;
            }

            if (dot < 0)
            {
                var digits = s[start..I];
                if (digits.Length is 0 or > 15)
                {
                    return null;
                }

                var n = long.Parse(digits, System.Globalization.CultureInfo.InvariantCulture);
                return new Integer(neg ? -n : n);
            }

            var intDigits = dot - start;
            var fracDigits = I - dot - 1;
            return intDigits is >= 1 and <= 12 && fracDigits is >= 1 and <= 3 ? OtherItem : null;
        }

        /// <summary>§4.2.5: printable ASCII, with <c>\"</c> and <c>\\</c> escapes only.</summary>
        public string? String()
        {
            if (!Eat('"'))
            {
                return null;
            }

            var sb = new StringBuilder();
            while (true)
            {
                var c = Peek();
                if (c < 0)
                {
                    return null;
                }

                I++;
                switch (c)
                {
                    case '"':
                        return sb.ToString();
                    case '\\':
                        var e = Peek();
                        if (e is not ('"' or '\\'))
                        {
                            return null;
                        }

                        I++;
                        sb.Append((char)e);
                        break;
                    case >= 0x20 and <= 0x7e:
                        sb.Append((char)c);
                        break;
                    default:
                        return null;
                }
            }
        }

        /// <summary>§4.2.10: <c>"</c> then printable ASCII and lowercase <c>%xx</c> escapes of UTF-8, then <c>"</c>.</summary>
        private bool DisplayString()
        {
            if (!Eat('"'))
            {
                return false;
            }

            var bytes = new List<byte>();
            while (true)
            {
                var c = Peek();
                if (c < 0)
                {
                    return false;
                }

                I++;
                switch (c)
                {
                    case '"':
                        try
                        {
                            StrictUtf8.Encoding.GetString(bytes.ToArray());
                            return true;
                        }
                        catch (DecoderFallbackException)
                        {
                            return false;
                        }

                    case '%':
                        if (I + 2 > s.Length || WireText.ParseHex(s.Substring(I, 2), lowerOnly: true) is not { } h)
                        {
                            return false;
                        }

                        bytes.Add(h[0]);
                        I += 2;
                        break;
                    case >= 0x20 and <= 0x7e:
                        bytes.Add((byte)c);
                        break;
                    default:
                        return false;
                }
            }
        }

        /// <summary>§4.2.1.2: <c>(</c> items separated by SP <c>)</c>, then parameters.</summary>
        public bool InnerList()
        {
            if (!Eat('('))
            {
                return false;
            }

            while (true)
            {
                Sp();
                if (Eat(')'))
                {
                    return Params();
                }

                if (Bare() is null || !Params())
                {
                    return false;
                }

                if (Peek() is not (' ' or ')'))
                {
                    return false;
                }
            }
        }
    }
}
