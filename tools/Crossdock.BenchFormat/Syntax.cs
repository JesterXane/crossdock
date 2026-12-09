using System.Globalization;
using System.Text;

namespace Crossdock.BenchFormat;

/// <summary>Why a file was rejected: the 1-based line (0 for the file as a whole), the field as
/// <c>record.key</c> when the problem is in one field, and the reason. The same three facts the Rust parser's
/// <c>ParseError</c> gives.</summary>
public sealed class BenchFormatException(int line, string? field, string reason)
    : Exception(field is null ? $"line {line}: {reason}" : $"line {line} ({field}): {reason}")
{
    public int Line { get; } = line;
    public string? Field { get; } = field;
    public string Reason { get; } = reason;
}

/// <summary>One record line: its type and its fields, values unquoted.</summary>
internal sealed record RecordLine(int Number, string Kind, IReadOnlyList<(string Key, string Value, bool Quoted)> Fields);

/// <summary>The syntax both kinds of file share (wiki CrossDB-Bench-Result-Format, "Syntax").</summary>
internal static class Syntax
{
    /// <summary>A value with no space, quote, backslash or control character, and not empty, is written bare.
    /// Control characters are Unicode category Cc in both Rust (<c>char::is_control</c>) and .NET
    /// (<c>char.IsControl</c>).</summary>
    public static bool IsBare(string s) =>
        s.Length > 0 && s.All(c => c is not (' ' or '"' or '\\') && !char.IsControl(c));

    /// <summary>A text value as the Rust writer writes it: bare when it can be, quoted otherwise, with control
    /// characters replaced by spaces.</summary>
    public static string Text(string s)
    {
        var clean = new string(s.Select(c => char.IsControl(c) ? ' ' : c).ToArray());
        if (IsBare(clean))
            return clean;
        var sb = new StringBuilder("\"", clean.Length + 2);
        foreach (var c in clean)
        {
            if (c is '"' or '\\')
                sb.Append('\\');
            sb.Append(c);
        }
        return sb.Append('"').ToString();
    }

    private static readonly UTF8Encoding StrictUtf8 = new(encoderShouldEmitUTF8Identifier: false, throwOnInvalidBytes: true);

    /// <summary>A file's bytes as text: strict UTF-8, as Rust's <c>String::from_utf8</c>. A byte order mark is kept
    /// as U+FEFF (<c>GetString</c> never strips one), so it fails the header check as it does in Rust.</summary>
    public static string Decode(byte[] bytes)
    {
        try
        {
            return StrictUtf8.GetString(bytes);
        }
        catch (DecoderFallbackException)
        {
            throw new BenchFormatException(0, null, "the file is not valid UTF-8");
        }
    }

    /// <summary>Splits a file into numbered lines after the header, checking line feeds and carriage returns.</summary>
    public static List<(int Number, string Text)> Lines(string text, string header)
    {
        var cr = text.IndexOf('\r');
        if (cr >= 0)
            throw new BenchFormatException(
                text.AsSpan(0, cr).Count('\n') + 1, null, "carriage return (lines end with a line feed only)");
        if (!text.EndsWith('\n'))
            throw new BenchFormatException(0, null, "the file does not end with a line feed");
        var all = text[..^1].Split('\n');
        if (all[0] != header)
            throw new BenchFormatException(1, null, $"expected the header \"{header}\", found \"{all[0]}\"");
        return all.Skip(1).Select((l, i) => (i + 2, l)).ToList();
    }

    public static RecordLine Tokenize(int number, string line)
    {
        // A .NET string can hold an unpaired surrogate, which no UTF-8 text (and no Rust string) can.
        for (var i = 0; i < line.Length; i++)
        {
            if (char.IsHighSurrogate(line[i]) && i + 1 < line.Length && char.IsLowSurrogate(line[i + 1]))
                i++;
            else if (char.IsSurrogate(line[i]))
                throw new BenchFormatException(number, null, "an unpaired UTF-16 surrogate");
        }

        var space = line.IndexOf(' ');
        var kind = space < 0 ? line : line[..space];
        var rest = space < 0 ? "" : line[(space + 1)..];
        if (kind.Length == 0 || !kind.All(c => c is >= 'a' and <= 'z'))
            throw new BenchFormatException(number, null, $"bad record type \"{kind}\"");
        var fields = new List<(string, string, bool)>();
        while (rest.Length > 0)
        {
            var eq = rest.IndexOf('=');
            if (eq < 0)
                throw new BenchFormatException(number, null, $"field without '=' in \"{rest}\"");
            var key = rest[..eq];
            if (key.Length == 0 || !key.All(c => c is (>= 'a' and <= 'z') or (>= '0' and <= '9') or '_'))
                throw new BenchFormatException(number, null, $"bad key \"{key}\"");
            var field = $"{kind}.{key}";
            var after = rest[(eq + 1)..];
            string value, next;
            var quoted = after.StartsWith('"');
            if (quoted)
            {
                var sb = new StringBuilder();
                var i = 1;
                var closed = false;
                while (i < after.Length)
                {
                    var c = after[i];
                    if (c == '"')
                    {
                        closed = true;
                        i++;
                        break;
                    }
                    if (c == '\\')
                    {
                        if (i + 1 < after.Length && after[i + 1] is '"' or '\\')
                        {
                            sb.Append(after[i + 1]);
                            i += 2;
                            continue;
                        }
                        throw new BenchFormatException(number, field, "bad escape (only \\\" and \\\\)");
                    }
                    if (char.IsControl(c))
                        throw new BenchFormatException(number, field, "control character in a value");
                    sb.Append(c);
                    i++;
                }
                if (!closed)
                    throw new BenchFormatException(number, field, "unterminated quoted value");
                value = sb.ToString();
                next = after[i..];
            }
            else
            {
                var end = after.IndexOf(' ');
                var v = end < 0 ? after : after[..end];
                if (!IsBare(v))
                    throw new BenchFormatException(number, field, $"bad bare value \"{v}\"");
                value = v;
                next = after[v.Length..];
            }
            fields.Add((key, value, quoted));
            if (next.Length == 0)
                rest = "";
            else if (!next.StartsWith(' ') || next.StartsWith("  ", StringComparison.Ordinal))
                throw new BenchFormatException(number, null, "fields must be separated by one space");
            else if (next.Length == 1)
                throw new BenchFormatException(number, null, "trailing space");
            else
                rest = next[1..];
        }
        return new RecordLine(number, kind, fields);
    }

    /// <summary>Rust's <c>f64::from_str</c> grammar for finite decimal numbers: an optional sign, digits with an
    /// optional point (at least one digit on one side), and an optional exponent. "inf" and "nan" parse in Rust
    /// but are not finite, so the format rejects them either way.</summary>
    public static double? Number(string v)
    {
        var i = 0;
        if (i < v.Length && v[i] is '+' or '-')
            i++;
        var intDigits = Digits(v, ref i);
        var fracDigits = 0;
        if (i < v.Length && v[i] == '.')
        {
            i++;
            fracDigits = Digits(v, ref i);
        }
        if (intDigits + fracDigits == 0)
            return null;
        if (i < v.Length && v[i] is 'e' or 'E')
        {
            i++;
            if (i < v.Length && v[i] is '+' or '-')
                i++;
            if (Digits(v, ref i) == 0)
                return null;
        }
        if (i != v.Length)
            return null;
        // .NET Core 3.0 and later parse IEEE-correctly (round to nearest), as Rust does.
        var x = double.Parse(v, NumberStyles.AllowLeadingSign | NumberStyles.AllowDecimalPoint | NumberStyles.AllowExponent,
            CultureInfo.InvariantCulture);
        return double.IsFinite(x) ? x : null;
    }

    private static int Digits(string v, ref int i)
    {
        var start = i;
        while (i < v.Length && v[i] is >= '0' and <= '9')
            i++;
        return i - start;
    }
}

/// <summary>Typed access to a record's fields after checking it has exactly the keys, in order.</summary>
internal sealed class Fields
{
    private readonly RecordLine line;

    public Fields(RecordLine line, string kind, string[] keys)
    {
        if (line.Kind != kind)
            throw new BenchFormatException(line.Number, null, $"expected a {kind} record, found {line.Kind}");
        var got = line.Fields.Select(f => f.Key).ToArray();
        if (!got.SequenceEqual(keys))
            throw new BenchFormatException(line.Number, null,
                $"{kind} needs the keys {string.Join(' ', keys)} in that order, found {string.Join(' ', got)}");
        this.line = line;
    }

    private string FieldName(int i) => $"{line.Kind}.{line.Fields[i].Key}";

    public string Text(int i) => line.Fields[i].Value;

    /// <summary>Whether the field is the bare word <c>none</c>: an absent optional value. A quoted
    /// <c>"none"</c> is the text none.</summary>
    public bool Absent(int i) => !line.Fields[i].Quoted && line.Fields[i].Value == "none";

    public string? OptText(int i) => Absent(i) ? null : Text(i);

    public ulong Int(int i)
    {
        var v = Text(i);
        var canonical = v.Length > 0 && v.All(c => c is >= '0' and <= '9') && (v == "0" || v[0] != '0');
        if (canonical && ulong.TryParse(v, NumberStyles.None, CultureInfo.InvariantCulture, out var n))
            return n;
        throw new BenchFormatException(line.Number, FieldName(i), $"\"{v}\" is not an integer");
    }

    public double Number(int i) =>
        Syntax.Number(Text(i)) ?? throw new BenchFormatException(line.Number, FieldName(i), $"\"{Text(i)}\" is not a finite number");

    public double? OptNumber(int i) => Absent(i) ? null : Number(i);

    public bool Bool(int i) => Text(i) switch
    {
        "true" => true,
        "false" => false,
        var v => throw new BenchFormatException(line.Number, FieldName(i), $"\"{v}\" is not true or false"),
    };

    public string OneOf(int i, params string[] allowed) =>
        allowed.Contains(Text(i))
            ? Text(i)
            : throw new BenchFormatException(line.Number, FieldName(i), $"\"{Text(i)}\" is not one of {string.Join(", ", allowed)}");
}

/// <summary>The formats' field syntax, for other text that reuses it: the bench-triage marker in a Linear comment
/// (DB 9 decision 38), whose leading word is not a record type.</summary>
public static class RecordSyntax
{
    /// <summary><c>key=value</c> fields separated by one space, values written as text (bare or quoted).</summary>
    public static string Format(params (string Key, string Value)[] fields) =>
        string.Join(' ', fields.Select(f => $"{f.Key}={Syntax.Text(f.Value)}"));

    /// <summary>The values of <paramref name="fields"/>, which must have exactly <paramref name="keys"/> in order;
    /// throws <see cref="BenchFormatException"/> otherwise.</summary>
    public static string[] Parse(string fields, params string[] keys)
    {
        var parsed = new Fields(Syntax.Tokenize(1, "fields " + fields), "fields", keys);
        return keys.Select((_, i) => parsed.Text(i)).ToArray();
    }
}
