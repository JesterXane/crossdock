using System.Buffers;
using System.Text;

namespace Crossdock.Rpc;

/// <summary>The kind of a <see cref="JsonValue"/>.</summary>
public enum JsonKind
{
    Null,
    Bool,
    Number,
    String,
    Array,
    Object,
}

/// <summary>
/// A JSON value (RFC 8259), a port of Rust's <c>arch_json::Value</c> (decision 48). Objects keep their members in
/// order. Numbers keep their text, so reading and writing never changes a number's digits.
/// </summary>
public sealed class JsonValue
{
    private JsonValue(JsonKind kind, bool flag = false, string? text = null, List<JsonValue>? items = null,
        List<KeyValuePair<string, JsonValue>>? members = null)
    {
        Kind = kind;
        Flag = flag;
        Text = text;
        Items = items;
        Members = members;
    }

    public JsonKind Kind { get; }

    private bool Flag { get; }

    /// <summary>A string's value, or a number's text.</summary>
    private string? Text { get; }

    private List<JsonValue>? Items { get; }

    private List<KeyValuePair<string, JsonValue>>? Members { get; }

    public static JsonValue Null { get; } = new(JsonKind.Null);

    public static JsonValue True { get; } = new(JsonKind.Bool, flag: true);

    public static JsonValue False { get; } = new(JsonKind.Bool, flag: false);

    public static JsonValue Bool(bool b) => b ? True : False;

    public static JsonValue Str(string s) => new(JsonKind.String, text: s);

    /// <summary>A number whose text the caller has already checked against RFC 8259 §6's grammar.</summary>
    public static JsonValue NumberText(string text) => new(JsonKind.Number, text: text);

    public static JsonValue Number(long v) => NumberText(v.ToString(System.Globalization.CultureInfo.InvariantCulture));

    public static JsonValue Number(ulong v) => NumberText(v.ToString(System.Globalization.CultureInfo.InvariantCulture));

    public static JsonValue Array(List<JsonValue> items) => new(JsonKind.Array, items: items);

    public static JsonValue Object(List<KeyValuePair<string, JsonValue>> members) =>
        new(JsonKind.Object, members: members);

    public bool AsBool => Kind == JsonKind.Bool ? Flag : throw new InvalidOperationException("not a boolean");

    /// <summary>A string's value.</summary>
    public string AsString => Kind == JsonKind.String ? Text! : throw new InvalidOperationException("not a string");

    /// <summary>A number's text.</summary>
    public string AsNumberText => Kind == JsonKind.Number ? Text! : throw new InvalidOperationException("not a number");

    public IReadOnlyList<JsonValue> AsArray =>
        Kind == JsonKind.Array ? Items! : throw new InvalidOperationException("not an array");

    public IReadOnlyList<KeyValuePair<string, JsonValue>> AsObject =>
        Kind == JsonKind.Object ? Members! : throw new InvalidOperationException("not an object");

    /// <summary>The member <paramref name="name"/> of an object, or null.</summary>
    public JsonValue? Get(string name)
    {
        if (Kind != JsonKind.Object)
        {
            return null;
        }

        foreach (var m in Members!)
        {
            if (m.Key == name)
            {
                return m.Value;
            }
        }

        return null;
    }

    /// <summary>The number as an unsigned integer, if it is one without sign, fraction or exponent and fits.</summary>
    public ulong? AsUInt64()
    {
        if (Kind != JsonKind.Number || !Text!.All(char.IsAsciiDigit))
        {
            return null;
        }

        return ulong.TryParse(Text, System.Globalization.NumberStyles.None,
            System.Globalization.CultureInfo.InvariantCulture, out var v) ? v : null;
    }

    /// <summary>The number as a signed integer, if it is one without fraction or exponent and fits.</summary>
    public long? AsInt64()
    {
        if (Kind != JsonKind.Number)
        {
            return null;
        }

        var digits = Text!.StartsWith('-') ? Text[1..] : Text;
        if (!digits.All(char.IsAsciiDigit))
        {
            return null;
        }

        return long.TryParse(Text, System.Globalization.NumberStyles.AllowLeadingSign,
            System.Globalization.CultureInfo.InvariantCulture, out var v) ? v : null;
    }

    /// <summary>Appends the canonical text of this value: no whitespace, members in order.</summary>
    public void Write(StringBuilder out_)
    {
        switch (Kind)
        {
            case JsonKind.Null: out_.Append("null"); break;
            case JsonKind.Bool: out_.Append(Flag ? "true" : "false"); break;
            case JsonKind.Number: out_.Append(Text); break;
            case JsonKind.String: Json.WriteString(Text!, out_); break;
            case JsonKind.Array:
                out_.Append('[');
                for (var i = 0; i < Items!.Count; i++)
                {
                    if (i > 0)
                    {
                        out_.Append(',');
                    }

                    Items[i].Write(out_);
                }

                out_.Append(']');
                break;
            default:
                out_.Append('{');
                for (var i = 0; i < Members!.Count; i++)
                {
                    if (i > 0)
                    {
                        out_.Append(',');
                    }

                    Json.WriteString(Members[i].Key, out_);
                    out_.Append(':');
                    Members[i].Value.Write(out_);
                }

                out_.Append('}');
                break;
        }
    }

    /// <summary>The canonical text of this value.</summary>
    public string ToText()
    {
        var sb = new StringBuilder();
        Write(sb);
        return sb.ToString();
    }

    public override string ToString() => ToText();
}

/// <summary>Why a JSON text was refused.</summary>
public enum JsonErrorKind
{
    TooLarge,
    TooDeep,
    UnexpectedEnd,
    Unexpected,
    Trailing,
    InvalidUtf8,
    InvalidNumber,
    InvalidEscape,
    UnpairedSurrogate,
    ControlCharacter,
    DuplicateName,
}

/// <summary>A refused JSON text: what was wrong, and the byte offset where it was found.</summary>
public sealed class JsonParseException(JsonErrorKind kind, int offset)
    : Exception($"{Describe(kind)} at byte {offset}")
{
    public JsonErrorKind Kind { get; } = kind;

    public int Offset { get; } = offset;

    private static string Describe(JsonErrorKind kind) => kind switch
    {
        JsonErrorKind.TooLarge => "the text is larger than the limit",
        JsonErrorKind.TooDeep => "arrays and objects are nested deeper than the limit",
        JsonErrorKind.UnexpectedEnd => "the text ends inside a value",
        JsonErrorKind.Unexpected => "unexpected character",
        JsonErrorKind.Trailing => "text after the value",
        JsonErrorKind.InvalidUtf8 => "invalid UTF-8",
        JsonErrorKind.InvalidNumber => "invalid number",
        JsonErrorKind.InvalidEscape => "invalid escape",
        JsonErrorKind.UnpairedSurrogate => "an escape is an unpaired surrogate",
        JsonErrorKind.ControlCharacter => "a control character in a string must be escaped",
        _ => "duplicate member name",
    };
}

/// <summary>
/// A strict RFC 8259 parser and the canonical writer, ported from Rust's <c>arch_json</c> (decision 48). It accepts
/// exactly the grammar of RFC 8259 §2 to §7 over UTF-8 input (§8.1), with no extensions, and refuses duplicate member
/// names and <c>\u</c> escapes that are unpaired surrogates (§8.2). Rule 19's conditions for it are deferred to
/// ARCH 7m (JAM-1078).
/// </summary>
public static class Json
{
    /// <summary>
    /// Appends <paramref name="s"/> as a JSON string: <c>"</c> and <c>\</c> escaped, U+0000 to U+001F escaped with
    /// their short form where RFC 8259 §7 has one and <c>\u00xx</c> (lowercase hex) otherwise, everything else as is.
    /// </summary>
    public static void WriteString(string s, StringBuilder out_)
    {
        out_.Append('"');
        foreach (var c in s)
        {
            switch (c)
            {
                case '"': out_.Append("\\\""); break;
                case '\\': out_.Append("\\\\"); break;
                case '\b': out_.Append("\\b"); break;
                case '\f': out_.Append("\\f"); break;
                case '\n': out_.Append("\\n"); break;
                case '\r': out_.Append("\\r"); break;
                case '\t': out_.Append("\\t"); break;
                case < ' ':
                    const string hex = "0123456789abcdef";
                    out_.Append("\\u00").Append(hex[c >> 4]).Append(hex[c & 15]);
                    break;
                default: out_.Append(c); break;
            }
        }

        out_.Append('"');
    }

    /// <summary>
    /// Parses one JSON text (RFC 8259 §2: whitespace, one value, whitespace) of at most
    /// <paramref name="maxBytes"/> bytes, with arrays and objects nested at most <paramref name="maxDepth"/> deep
    /// (a scalar at the top level is depth 0).
    /// </summary>
    public static JsonValue Parse(ReadOnlySpan<byte> input, int maxDepth, int maxBytes)
    {
        if (input.Length > maxBytes)
        {
            throw new JsonParseException(JsonErrorKind.TooLarge, maxBytes);
        }

        var bad = FirstInvalidUtf8(input);
        if (bad >= 0)
        {
            throw new JsonParseException(JsonErrorKind.InvalidUtf8, bad);
        }

        var p = new Parser(input, maxDepth);
        p.Ws();
        var v = p.Value(0);
        p.Ws();
        if (p.I != input.Length)
        {
            throw p.Err(JsonErrorKind.Trailing);
        }

        return v;
    }

    /// <summary>The offset of the first byte that does not start a well-formed UTF-8 sequence, or -1.</summary>
    private static int FirstInvalidUtf8(ReadOnlySpan<byte> s)
    {
        var i = 0;
        while (i < s.Length)
        {
            if (s[i] < 0x80)
            {
                i++;
                continue;
            }

            if (Rune.DecodeFromUtf8(s[i..], out _, out var n) != OperationStatus.Done)
            {
                return i;
            }

            i += n;
        }

        return -1;
    }

    private ref struct Parser(ReadOnlySpan<byte> s, int maxDepth)
    {
        private readonly ReadOnlySpan<byte> _s = s;
        public int I;

        public readonly JsonParseException Err(JsonErrorKind kind) => new(kind, I);

        private readonly int Peek() => I < _s.Length ? _s[I] : -1;

        public void Ws()
        {
            while (Peek() is ' ' or '\t' or '\n' or '\r')
            {
                I++;
            }
        }

        private void Expect(byte b)
        {
            var c = Peek();
            if (c == b)
            {
                I++;
                return;
            }

            throw Err(c < 0 ? JsonErrorKind.UnexpectedEnd : JsonErrorKind.Unexpected);
        }

        private JsonValue Literal(string word, JsonValue v)
        {
            foreach (var b in word)
            {
                Expect((byte)b);
            }

            return v;
        }

        public JsonValue Value(int depth)
        {
            switch (Peek())
            {
                case -1: throw Err(JsonErrorKind.UnexpectedEnd);
                case 'n': return Literal("null", JsonValue.Null);
                case 't': return Literal("true", JsonValue.True);
                case 'f': return Literal("false", JsonValue.False);
                case '"': return JsonValue.Str(String());
                case '-' or (>= '0' and <= '9'): return Number();
                case '[':
                {
                    if (depth >= maxDepth)
                    {
                        throw Err(JsonErrorKind.TooDeep);
                    }

                    I++;
                    var items = new List<JsonValue>();
                    Ws();
                    if (Peek() == ']')
                    {
                        I++;
                        return JsonValue.Array(items);
                    }

                    while (true)
                    {
                        Ws();
                        items.Add(Value(depth + 1));
                        Ws();
                        switch (Peek())
                        {
                            case ',': I++; break;
                            case ']': I++; return JsonValue.Array(items);
                            case -1: throw Err(JsonErrorKind.UnexpectedEnd);
                            default: throw Err(JsonErrorKind.Unexpected);
                        }
                    }
                }

                case '{':
                {
                    if (depth >= maxDepth)
                    {
                        throw Err(JsonErrorKind.TooDeep);
                    }

                    I++;
                    var members = new List<KeyValuePair<string, JsonValue>>();
                    var names = new HashSet<string>(StringComparer.Ordinal);
                    Ws();
                    if (Peek() == '}')
                    {
                        I++;
                        return JsonValue.Object(members);
                    }

                    while (true)
                    {
                        Ws();
                        var at = I;
                        if (Peek() != '"')
                        {
                            throw Err(Peek() < 0 ? JsonErrorKind.UnexpectedEnd : JsonErrorKind.Unexpected);
                        }

                        var name = String();
                        if (!names.Add(name))
                        {
                            throw new JsonParseException(JsonErrorKind.DuplicateName, at);
                        }

                        Ws();
                        Expect((byte)':');
                        Ws();
                        var v = Value(depth + 1);
                        members.Add(new(name, v));
                        Ws();
                        switch (Peek())
                        {
                            case ',': I++; break;
                            case '}': I++; return JsonValue.Object(members);
                            case -1: throw Err(JsonErrorKind.UnexpectedEnd);
                            default: throw Err(JsonErrorKind.Unexpected);
                        }
                    }
                }

                default: throw Err(JsonErrorKind.Unexpected);
            }
        }

        private readonly JsonParseException BadNumber() =>
            Err(I >= _s.Length ? JsonErrorKind.UnexpectedEnd : JsonErrorKind.InvalidNumber);

        private static bool Digit(int c) => c is >= '0' and <= '9';

        /// <summary>RFC 8259 §6: <c>[ minus ] int [ frac ] [ exp ]</c>.</summary>
        private JsonValue Number()
        {
            var start = I;
            if (Peek() == '-')
            {
                I++;
            }

            if (Peek() == '0')
            {
                I++;
            }
            else if (Peek() is >= '1' and <= '9')
            {
                while (Digit(Peek()))
                {
                    I++;
                }
            }
            else
            {
                throw BadNumber();
            }

            if (Peek() == '.')
            {
                I++;
                if (!Digit(Peek()))
                {
                    throw BadNumber();
                }

                while (Digit(Peek()))
                {
                    I++;
                }
            }

            if (Peek() is 'e' or 'E')
            {
                I++;
                if (Peek() is '+' or '-')
                {
                    I++;
                }

                if (!Digit(Peek()))
                {
                    throw BadNumber();
                }

                while (Digit(Peek()))
                {
                    I++;
                }
            }

            // A digit straight after a number (for example `01`) is not part of any value.
            if (Digit(Peek()))
            {
                throw Err(JsonErrorKind.InvalidNumber);
            }

            return JsonValue.NumberText(Encoding.ASCII.GetString(_s[start..I]));
        }

        private int Hex4()
        {
            var v = 0;
            for (var k = 0; k < 4; k++)
            {
                var c = Peek();
                int d = c switch
                {
                    >= '0' and <= '9' => c - '0',
                    >= 'a' and <= 'f' => c - 'a' + 10,
                    >= 'A' and <= 'F' => c - 'A' + 10,
                    -1 => throw Err(JsonErrorKind.UnexpectedEnd),
                    _ => throw Err(JsonErrorKind.InvalidEscape),
                };
                v = (v * 16) + d;
                I++;
            }

            return v;
        }

        /// <summary>RFC 8259 §7. The input is already known to be UTF-8, so unescaped runs are copied whole.</summary>
        private string String()
        {
            Expect((byte)'"');
            var sb = new StringBuilder();
            while (true)
            {
                var run = I;
                while (Peek() is >= 0x20 and not '"' and not '\\')
                {
                    I++;
                }

                sb.Append(Encoding.UTF8.GetString(_s[run..I]));
                switch (Peek())
                {
                    case -1: throw Err(JsonErrorKind.UnexpectedEnd);
                    case '"': I++; return sb.ToString();
                    case '\\':
                    {
                        I++;
                        var c = Peek();
                        if (c < 0)
                        {
                            throw Err(JsonErrorKind.UnexpectedEnd);
                        }

                        var escAt = I - 1;
                        I++;
                        switch (c)
                        {
                            case '"': sb.Append('"'); break;
                            case '\\': sb.Append('\\'); break;
                            case '/': sb.Append('/'); break;
                            case 'b': sb.Append('\b'); break;
                            case 'f': sb.Append('\f'); break;
                            case 'n': sb.Append('\n'); break;
                            case 'r': sb.Append('\r'); break;
                            case 't': sb.Append('\t'); break;
                            case 'u':
                            {
                                var hi = Hex4();
                                if (hi is >= 0xD800 and < 0xDC00)
                                {
                                    if (I + 1 >= _s.Length || _s[I] != '\\' || _s[I + 1] != 'u')
                                    {
                                        throw new JsonParseException(JsonErrorKind.UnpairedSurrogate, escAt);
                                    }

                                    I += 2;
                                    var lo = Hex4();
                                    if (lo is < 0xDC00 or >= 0xE000)
                                    {
                                        throw new JsonParseException(JsonErrorKind.UnpairedSurrogate, escAt);
                                    }

                                    sb.Append((char)hi).Append((char)lo);
                                }
                                else if (hi is >= 0xDC00 and < 0xE000)
                                {
                                    throw new JsonParseException(JsonErrorKind.UnpairedSurrogate, escAt);
                                }
                                else
                                {
                                    sb.Append((char)hi);
                                }

                                break;
                            }

                            default: throw new JsonParseException(JsonErrorKind.InvalidEscape, escAt);
                        }

                        break;
                    }

                    default: throw Err(JsonErrorKind.ControlCharacter);
                }
            }
        }
    }
}
