using System.Text;

namespace Crossdock.Rpc;

// Codec objects (decision 47): each knows the cxw and JSON rules for one IDL type, so the generated `.Wire.g.cs` only
// lists a record's fields and the codec of each (wiki ARCH-RPC-Format, "The cxw encoding" and "JSON mapping"). A port
// of Rust's `arch_wire::codec`, with the same names where C# allows:
//
// - an ICodec<T> encodes one value of a type: a scalar, an enum (EnumCodec), a record (Rec), or a LEN wrapper (Wrap
//   for a list item that is a list or map, OptItemValue/OptItemRef for an item of `list<T?>`);
// - an IField<T> encodes a record field, with the field rules: Req for a required field, OptValue/OptRef for `T?`,
//   ListField, MapField and OptColl for an optional list or map;
// - an IRecordCodec<T> encodes a record's fields; the generated code implements it for each record, and Rec makes it
//   an ICodec<T>.
//
// C# differs from Rust in three ways. `T?` is Nullable<T> for a value type and an annotation for a reference type, so
// each optional wrapper comes in a Value and a Ref form. A reference may be null where the contract requires a value;
// writing one is refused with `missing-field`. And a string may hold a lone surrogate, which is not Unicode text;
// writing one is refused with `bad-utf8`.

/// <summary>Encodes one value of a type.</summary>
public interface ICodec<T>
{
    /// <summary>The wire type of one value.</summary>
    WireType Wire { get; }

    /// <summary>Writes one value, after its tag: a varint, fixed bytes, or a LEN value with its length.</summary>
    void Write(CxwWriter w, T v);

    /// <summary>Reads one value of <see cref="Wire"/>, whose tag the caller has read and checked.</summary>
    T Read(CxwReader r);

    JsonValue ToJson(T v);

    /// <summary>Reads a JSON value inside a record at depth <paramref name="depth"/> (decision 29).</summary>
    T ReadJson(JsonValue v, int depth);

    /// <summary>Whether this is an enum, whose unknown numbers read as absent in an optional position.</summary>
    bool IsEnum => false;

    /// <summary>Whether null is a value of this codec: an optional list item (<c>[T?]</c>).</summary>
    bool AcceptsNull => false;
}

/// <summary>Where a field's occurrences are collected while a record is read.</summary>
public struct Slot<T>
{
    public bool Has;
    public T Value;

    public void Set(T v)
    {
        Has = true;
        Value = v;
    }
}

/// <summary>
/// Encodes a record field of a type, with the field rules. A read collects every occurrence of the field in a slot,
/// then <see cref="Finish"/> gives the value.
/// </summary>
public interface IField<T>
{
    void WriteField(CxwWriter w, uint field, T v);

    void ReadField(CxwReader r, uint field, WireType wire, ref Slot<T> slot);

    /// <summary>The value from the slot; <c>missing-field</c> for a required field never seen.</summary>
    T Finish(Slot<T> slot, uint field);

    /// <summary>The JSON member's value, or null to leave the member out.</summary>
    JsonValue? ToJsonMember(T v);

    /// <summary>Reads the member, null when it is absent.</summary>
    T ReadJsonMember(JsonValue? v, int depth);
}

/// <summary>Encodes a record's fields. The generated code implements it for each record and each implicit record.</summary>
public interface IRecordCodec<T>
{
    void WriteBody(CxwWriter w, T v);

    /// <summary>Reads the fields to the end of <paramref name="r"/>.</summary>
    T ReadBody(CxwReader r);

    JsonValue ToJson(T v);

    /// <summary>Reads a JSON object as the record, at depth <paramref name="depth"/>, which the caller has checked.</summary>
    T ReadJson(JsonValue v, int depth);
}

/// <summary>
/// A type argument of a generic record, which its fields use both as an item (<see cref="ICodec{T}"/>:
/// <c>list&lt;T&gt;</c>) and as a field (<see cref="IField{T}"/>: <c>first: T</c>).
/// </summary>
public interface IArg<T> : ICodec<T>, IField<T>
{
}

/// <summary>A map key's JSON text and order: a key is <c>boolean</c>, an integer type, <c>text</c>, <c>uuid</c> or <c>date</c>.</summary>
public interface IKeyCodec<T> : ICodec<T>
{
    string KeyText(T k);

    T ParseKey(string s);

    /// <summary>The order of keys on the wire: the order Rust's <c>Ord</c> gives the key type.</summary>
    int CompareKeys(T a, T b);
}

/// <summary>Messages and the shared helpers of the codec objects.</summary>
public static class WireCodec
{
    /// <summary>
    /// The deepest nesting of JSON arrays and objects the JSON debug mode parses (decision 31): 1024 lets the
    /// 64-record depth limit decide, as it does in cxw.
    /// </summary>
    public const int JsonMaxNesting = 1024;

    /// <summary>The default largest message: 4 MiB.</summary>
    public const int DefaultMaxMessageBytes = 4 << 20;

    /// <summary>The cxw message of a record.</summary>
    public static byte[] Encode<T>(IRecordCodec<T> codec, T v)
    {
        var w = new CxwWriter();
        codec.WriteBody(w, v);
        return w.ToArray();
    }

    /// <summary>Reads a cxw message as a record.</summary>
    public static T Decode<T>(IRecordCodec<T> codec, ReadOnlyMemory<byte> bytes) =>
        codec.ReadBody(new CxwReader(bytes));

    /// <summary>The JSON text of a record, in the canonical form.</summary>
    public static string EncodeJson<T>(IRecordCodec<T> codec, T v) => codec.ToJson(v).ToText();

    /// <summary>Reads a JSON text as a record (at depth 1), with the JSON debug mode's limits.</summary>
    public static T DecodeJson<T>(IRecordCodec<T> codec, ReadOnlySpan<byte> text)
    {
        JsonValue v;
        try
        {
            v = Json.Parse(text, JsonMaxNesting, DefaultMaxMessageBytes);
        }
        catch (JsonParseException e)
        {
            throw new WireException(WireCode.BadJson, e.Message);
        }

        if (v.Kind != JsonKind.Object)
        {
            throw WrongType("an object", v);
        }

        return codec.ReadJson(v, 1);
    }

    /// <summary>The members of a record object, by name, in <paramref name="names"/> order; <c>unknown-member</c> for any other.</summary>
    public static JsonValue?[] Members(JsonValue v, string[] names)
    {
        if (v.Kind != JsonKind.Object)
        {
            throw WrongType("an object", v);
        }

        var out_ = new JsonValue?[names.Length];
        foreach (var (name, value) in v.AsObject)
        {
            var i = Array.IndexOf(names, name);
            if (i < 0)
            {
                throw new WireException(WireCode.UnknownMember, $"unknown member `{name}`");
            }

            out_[i] = value;
        }

        return out_;
    }

    public static WireException WrongType(string want, JsonValue got)
    {
        var kind = got.Kind switch
        {
            JsonKind.Null => "null",
            JsonKind.Bool => "a boolean",
            JsonKind.Number => "a number",
            JsonKind.String => "a string",
            JsonKind.Array => "an array",
            _ => "an object",
        };
        return new WireException(WireCode.WrongType, $"expected {want}, found {kind}");
    }

    internal static string Str(JsonValue v, string want) =>
        v.Kind == JsonKind.String ? v.AsString : throw WrongType(want, v);

    internal static WireException Repeated(CxwReader r, uint field) =>
        r.Error(WireCode.RepeatedField, $"field {field} is repeated");

    internal static WireException TooMany(CxwReader r, uint field) =>
        r.Error(WireCode.TooManyItems, $"field {field} has more than {Cxw.MaxItems} items");

    internal static WireException Null() =>
        new(WireCode.MissingField, "a null value where the contract requires one");

    /// <summary>Reads a LEN implicit record whose field 1 is read with <paramref name="f"/>.</summary>
    internal static T ReadWrapped<T>(IField<T> f, CxwReader r)
    {
        var inner = r.Nested();
        var slot = default(Slot<T>);
        while (inner.NextField() is (var n, var wt))
        {
            if (n == 1)
            {
                f.ReadField(inner, 1, wt, ref slot);
            }
            else
            {
                inner.Skip(wt);
            }
        }

        return f.Finish(slot, 1);
    }

    internal static void WriteWrapped<T>(IField<T> f, CxwWriter w, T v) => w.Nested(inner => f.WriteField(inner, 1, v));
}

// ---------------------------------------------------------------------------------------------------------------
// Fields

/// <summary>A required field (not a list or map): always written, read exactly once.</summary>
public sealed class Req<T>(ICodec<T> codec) : IField<T>
{
    public void WriteField(CxwWriter w, uint field, T v)
    {
        if (v is null)
        {
            throw WireCodec.Null().Within($"field {field}");
        }

        w.Tag(field, codec.Wire);
        codec.Write(w, v);
    }

    public void ReadField(CxwReader r, uint field, WireType wire, ref Slot<T> slot)
    {
        r.Expect(field, wire, codec.Wire);
        if (slot.Has)
        {
            throw WireCodec.Repeated(r, field);
        }

        slot.Set(codec.Read(r));
    }

    public T Finish(Slot<T> slot, uint field) =>
        slot.Has ? slot.Value : throw new WireException(WireCode.MissingField, $"required field {field} is missing");

    public JsonValue? ToJsonMember(T v) => v is null ? throw WireCodec.Null() : codec.ToJson(v);

    public T ReadJsonMember(JsonValue? v, int depth) => v switch
    {
        null => throw new WireException(WireCode.MissingField, "a required field is missing"),
        { Kind: JsonKind.Null } => throw new WireException(WireCode.WrongType, "null for a required field"),
        _ => codec.ReadJson(v, depth),
    };
}

/// <summary>The shared rules of an optional field <c>T?</c> (not a list or map): written only when present.</summary>
internal static class OptRules
{
    public static bool ReadOne<T>(ICodec<T> codec, CxwReader r, uint field, WireType wire, bool has, out T value)
    {
        r.Expect(field, wire, codec.Wire);
        if (has)
        {
            throw WireCodec.Repeated(r, field);
        }

        try
        {
            value = codec.Read(r);
            return true;
        }
        catch (WireException e) when (e.Code == WireCode.UnknownEnum && codec.IsEnum)
        {
            // An enum number this reader doesn't know reads as absent here (wiki "Enums").
            value = default!;
            return false;
        }
    }
}

/// <summary>An optional field <c>T?</c> of a value type.</summary>
public sealed class OptValue<T>(ICodec<T> codec) : IField<T?>
    where T : struct
{
    public void WriteField(CxwWriter w, uint field, T? v)
    {
        if (v is { } x)
        {
            w.Tag(field, codec.Wire);
            codec.Write(w, x);
        }
    }

    public void ReadField(CxwReader r, uint field, WireType wire, ref Slot<T?> slot)
    {
        var known = OptRules.ReadOne(codec, r, field, wire, slot.Has, out var v);
        slot.Set(known ? v : null);
    }

    public T? Finish(Slot<T?> slot, uint field) => slot.Has ? slot.Value : null;

    public JsonValue? ToJsonMember(T? v) => v is { } x ? codec.ToJson(x) : null;

    public T? ReadJsonMember(JsonValue? v, int depth) =>
        v is null || v.Kind == JsonKind.Null ? null : codec.ReadJson(v, depth);
}

/// <summary>An optional field <c>T?</c> of a reference type.</summary>
public sealed class OptRef<T>(ICodec<T> codec) : IField<T?>
    where T : class
{
    public void WriteField(CxwWriter w, uint field, T? v)
    {
        if (v is not null)
        {
            w.Tag(field, codec.Wire);
            codec.Write(w, v);
        }
    }

    public void ReadField(CxwReader r, uint field, WireType wire, ref Slot<T?> slot)
    {
        var known = OptRules.ReadOne(codec, r, field, wire, slot.Has, out var v);
        slot.Set(known ? v : null);
    }

    public T? Finish(Slot<T?> slot, uint field) => slot.Has ? slot.Value : null;

    public JsonValue? ToJsonMember(T? v) => v is not null ? codec.ToJson(v) : null;

    public T? ReadJsonMember(JsonValue? v, int depth) =>
        v is null || v.Kind == JsonKind.Null ? null : codec.ReadJson(v, depth);
}

/// <summary><c>list&lt;T&gt;</c>: packed when T is a VARINT, I32 or I64 type, else one field per item. Empty is no field.</summary>
public sealed class ListField<T>(ICodec<T> codec) : IField<IReadOnlyList<T>>
{
    public void WriteField(CxwWriter w, uint field, IReadOnlyList<T> v)
    {
        if (v is null)
        {
            throw WireCodec.Null().Within($"field {field}");
        }

        if (v.Count == 0)
        {
            return;
        }

        if (codec.Wire.Packs())
        {
            w.Tag(field, WireType.Len);
            w.Nested(inner =>
            {
                foreach (var x in v)
                {
                    codec.Write(inner, x);
                }
            });
        }
        else
        {
            foreach (var x in v)
            {
                if (x is null && !codec.AcceptsNull)
                {
                    throw WireCodec.Null().Within($"field {field}");
                }

                w.Tag(field, WireType.Len);
                codec.Write(w, x);
            }
        }
    }

    public void ReadField(CxwReader r, uint field, WireType wire, ref Slot<IReadOnlyList<T>> slot)
    {
        r.Expect(field, wire, WireType.Len);
        if (!slot.Has)
        {
            slot.Set(new List<T>());
        }

        var items = (List<T>)slot.Value;
        if (codec.Wire.Packs())
        {
            var p = r.Packed();
            while (!p.AtEnd)
            {
                if (items.Count == Cxw.MaxItems)
                {
                    throw WireCodec.TooMany(r, field);
                }

                items.Add(codec.Read(p));
            }
        }
        else
        {
            if (items.Count == Cxw.MaxItems)
            {
                throw WireCodec.TooMany(r, field);
            }

            items.Add(codec.Read(r));
        }
    }

    public IReadOnlyList<T> Finish(Slot<IReadOnlyList<T>> slot, uint field) => slot.Has ? slot.Value : [];

    public JsonValue? ToJsonMember(IReadOnlyList<T> v)
    {
        if (v is null)
        {
            throw WireCodec.Null();
        }

        var items = new List<JsonValue>(v.Count);
        foreach (var x in v)
        {
            items.Add(x is null && !codec.AcceptsNull ? throw WireCodec.Null() : codec.ToJson(x));
        }

        return JsonValue.Array(items);
    }

    public IReadOnlyList<T> ReadJsonMember(JsonValue? v, int depth)
    {
        if (v is null)
        {
            throw new WireException(WireCode.MissingField, "a required list is missing");
        }

        if (v.Kind != JsonKind.Array)
        {
            throw WireCodec.WrongType("an array", v);
        }

        var items = v.AsArray;
        if (items.Count > Cxw.MaxItems)
        {
            throw new WireException(WireCode.TooManyItems, $"more than {Cxw.MaxItems} items");
        }

        var out_ = new List<T>(items.Count);
        for (var i = 0; i < items.Count; i++)
        {
            try
            {
                out_.Add(codec.ReadJson(items[i], depth));
            }
            catch (WireException e)
            {
                throw e.Within($"item {i}");
            }
        }

        return out_;
    }
}

/// <summary>
/// <c>map&lt;K, V&gt;</c>: one LEN entry per key, an implicit record of the key (field 1) and the value (field 2, under
/// the record field rules), sorted by key. Empty is no field.
/// </summary>
public sealed class MapField<K, V>(IKeyCodec<K> key, IField<V> value) : IField<IReadOnlyDictionary<K, V>>
    where K : notnull
{
    private readonly Req<K> _key = new(key);

    private List<KeyValuePair<K, V>> Sorted(IReadOnlyDictionary<K, V> v)
    {
        if (v is null)
        {
            throw WireCodec.Null();
        }

        var entries = v.ToList();
        entries.Sort((a, b) => key.CompareKeys(a.Key, b.Key));
        return entries;
    }

    public void WriteField(CxwWriter w, uint field, IReadOnlyDictionary<K, V> v)
    {
        foreach (var (k, val) in Sorted(v))
        {
            w.Tag(field, WireType.Len);
            w.Nested(inner =>
            {
                _key.WriteField(inner, 1, k);
                value.WriteField(inner, 2, val);
            });
        }
    }

    public void ReadField(CxwReader r, uint field, WireType wire, ref Slot<IReadOnlyDictionary<K, V>> slot)
    {
        r.Expect(field, wire, WireType.Len);
        if (!slot.Has)
        {
            slot.Set(new Dictionary<K, V>());
        }

        var map = (Dictionary<K, V>)slot.Value;
        if (map.Count == Cxw.MaxItems)
        {
            throw WireCodec.TooMany(r, field);
        }

        var e = r.Nested();
        var k = default(Slot<K>);
        var val = default(Slot<V>);
        while (e.NextField() is (var n, var wt))
        {
            switch (n)
            {
                case 1: _key.ReadField(e, 1, wt, ref k); break;
                case 2: value.ReadField(e, 2, wt, ref val); break;
                default: e.Skip(wt); break;
            }
        }

        K keyValue;
        V valueValue;
        try
        {
            keyValue = _key.Finish(k, 1);
        }
        catch (WireException ex)
        {
            throw ex.Within("map key");
        }

        try
        {
            valueValue = value.Finish(val, 2);
        }
        catch (WireException ex)
        {
            throw ex.Within("map value");
        }

        if (!map.TryAdd(keyValue, valueValue))
        {
            throw r.Error(WireCode.RepeatedKey, $"field {field} repeats a key");
        }
    }

    public IReadOnlyDictionary<K, V> Finish(Slot<IReadOnlyDictionary<K, V>> slot, uint field) =>
        slot.Has ? slot.Value : new Dictionary<K, V>();

    public JsonValue? ToJsonMember(IReadOnlyDictionary<K, V> v)
    {
        var members = new List<KeyValuePair<string, JsonValue>>(v?.Count ?? 0);
        foreach (var (k, val) in Sorted(v!))
        {
            members.Add(new(key.KeyText(k), value.ToJsonMember(val) ?? JsonValue.Null));
        }

        return JsonValue.Object(members);
    }

    public IReadOnlyDictionary<K, V> ReadJsonMember(JsonValue? v, int depth)
    {
        if (v is null)
        {
            throw new WireException(WireCode.MissingField, "a required map is missing");
        }

        if (v.Kind != JsonKind.Object)
        {
            throw WireCodec.WrongType("an object", v);
        }

        var obj = v.AsObject;
        if (obj.Count > Cxw.MaxItems)
        {
            throw new WireException(WireCode.TooManyItems, $"more than {Cxw.MaxItems} items");
        }

        var map = new Dictionary<K, V>(obj.Count);
        foreach (var (k, val) in obj)
        {
            K parsed;
            V read;
            try
            {
                parsed = key.ParseKey(k);
            }
            catch (WireException e)
            {
                throw e.Within("map key");
            }

            try
            {
                read = value.ReadJsonMember(val, depth);
            }
            catch (WireException e)
            {
                throw e.Within($"map value `{k}`");
            }

            // The JSON reader refuses repeated member names, but two texts can name one key (uuids in two cases).
            if (!map.TryAdd(parsed, read))
            {
                throw new WireException(WireCode.BadFormat, $"map key `{k}` repeats another key");
            }
        }

        return map;
    }
}

/// <summary>
/// An optional list or map, <c>list&lt;T&gt;?</c> or <c>map&lt;K, V&gt;?</c>: one LEN field holding an implicit
/// record whose field 1 is the list or map, so absent and empty differ.
/// </summary>
public sealed class OptColl<T>(IField<T> inner) : IField<T?>
    where T : class
{
    public void WriteField(CxwWriter w, uint field, T? v)
    {
        if (v is not null)
        {
            w.Tag(field, WireType.Len);
            WireCodec.WriteWrapped(inner, w, v);
        }
    }

    public void ReadField(CxwReader r, uint field, WireType wire, ref Slot<T?> slot)
    {
        r.Expect(field, wire, WireType.Len);
        if (slot.Has)
        {
            throw WireCodec.Repeated(r, field);
        }

        slot.Set(WireCodec.ReadWrapped(inner, r));
    }

    public T? Finish(Slot<T?> slot, uint field) => slot.Has ? slot.Value : null;

    public JsonValue? ToJsonMember(T? v) => v is not null ? inner.ToJsonMember(v) : null;

    public T? ReadJsonMember(JsonValue? v, int depth) =>
        v is null || v.Kind == JsonKind.Null ? null : inner.ReadJsonMember(v, depth);
}

// ---------------------------------------------------------------------------------------------------------------
// LEN wrappers and records

/// <summary>A list item that is a list or map (decision 27): an implicit record whose field 1 is it.</summary>
public sealed class Wrap<T>(IField<T> inner) : ICodec<T>
{
    public WireType Wire => WireType.Len;

    public void Write(CxwWriter w, T v) => WireCodec.WriteWrapped(inner, w, v);

    public T Read(CxwReader r) => WireCodec.ReadWrapped(inner, r);

    public JsonValue ToJson(T v) => inner.ToJsonMember(v) ?? JsonValue.Null;

    public T ReadJson(JsonValue v, int depth) => inner.ReadJsonMember(v, depth);
}

/// <summary>An item of <c>list&lt;T?&gt;</c> of a value type: an implicit record whose field 1 is the item, absent when absent.</summary>
public sealed class OptItemValue<T>(ICodec<T> codec) : ICodec<T?>
    where T : struct
{
    private readonly OptValue<T> _opt = new(codec);

    public WireType Wire => WireType.Len;

    public bool IsEnum => false;

    public bool AcceptsNull => true;

    public void Write(CxwWriter w, T? v) => WireCodec.WriteWrapped(_opt, w, v);

    public T? Read(CxwReader r) => WireCodec.ReadWrapped(_opt, r);

    public JsonValue ToJson(T? v) => _opt.ToJsonMember(v) ?? JsonValue.Null;

    public T? ReadJson(JsonValue v, int depth) => _opt.ReadJsonMember(v, depth);
}

/// <summary>An item of <c>list&lt;T?&gt;</c> of a reference type.</summary>
public sealed class OptItemRef<T>(ICodec<T> codec) : ICodec<T?>
    where T : class
{
    private readonly OptRef<T> _opt = new(codec);

    public WireType Wire => WireType.Len;

    public bool AcceptsNull => true;

    public void Write(CxwWriter w, T? v) => WireCodec.WriteWrapped(_opt, w, v);

    public T? Read(CxwReader r) => WireCodec.ReadWrapped(_opt, r);

    public JsonValue ToJson(T? v) => _opt.ToJsonMember(v) ?? JsonValue.Null;

    public T? ReadJson(JsonValue v, int depth) => _opt.ReadJsonMember(v, depth);
}

/// <summary>A record as a value: a LEN holding its fields, one level deeper.</summary>
public sealed class Rec<T>(IRecordCodec<T> record) : ICodec<T>
{
    public WireType Wire => WireType.Len;

    public void Write(CxwWriter w, T v)
    {
        if (v is null)
        {
            throw WireCodec.Null();
        }

        w.Nested(inner => record.WriteBody(inner, v));
    }

    public T Read(CxwReader r) => record.ReadBody(r.Nested());

    public JsonValue ToJson(T v) => v is null ? throw WireCodec.Null() : record.ToJson(v);

    public T ReadJson(JsonValue v, int depth)
    {
        if (v.Kind != JsonKind.Object)
        {
            throw WireCodec.WrongType("an object", v);
        }

        depth++;
        if (depth > Cxw.MaxDepth)
        {
            throw new WireException(WireCode.TooDeep, $"records are nested more than {Cxw.MaxDepth} deep");
        }

        return record.ReadJson(v, depth);
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Type arguments

/// <summary>A type argument that is a plain type: <c>Page&lt;Money&gt;</c>.</summary>
public sealed class PlainArg<T>(ICodec<T> codec) : IArg<T>
{
    private readonly Req<T> _field = new(codec);

    public WireType Wire => codec.Wire;

    public bool IsEnum => codec.IsEnum;

    public void Write(CxwWriter w, T v) => codec.Write(w, v);

    public T Read(CxwReader r) => codec.Read(r);

    public JsonValue ToJson(T v) => codec.ToJson(v);

    public T ReadJson(JsonValue v, int depth) => codec.ReadJson(v, depth);

    public void WriteField(CxwWriter w, uint field, T v) => _field.WriteField(w, field, v);

    public void ReadField(CxwReader r, uint field, WireType wire, ref Slot<T> slot) =>
        _field.ReadField(r, field, wire, ref slot);

    public T Finish(Slot<T> slot, uint field) => _field.Finish(slot, field);

    public JsonValue? ToJsonMember(T v) => _field.ToJsonMember(v);

    public T ReadJsonMember(JsonValue? v, int depth) => _field.ReadJsonMember(v, depth);
}

/// <summary>A type argument that is an optional value type: <c>Page&lt;int32?&gt;</c>.</summary>
public sealed class OptArgValue<T>(ICodec<T> codec) : IArg<T?>
    where T : struct
{
    private readonly OptItemValue<T> _item = new(codec);
    private readonly OptValue<T> _field = new(codec);

    public WireType Wire => WireType.Len;

    public bool AcceptsNull => true;

    public void Write(CxwWriter w, T? v) => _item.Write(w, v);

    public T? Read(CxwReader r) => _item.Read(r);

    public JsonValue ToJson(T? v) => _item.ToJson(v);

    public T? ReadJson(JsonValue v, int depth) => _item.ReadJson(v, depth);

    public void WriteField(CxwWriter w, uint field, T? v) => _field.WriteField(w, field, v);

    public void ReadField(CxwReader r, uint field, WireType wire, ref Slot<T?> slot) =>
        _field.ReadField(r, field, wire, ref slot);

    public T? Finish(Slot<T?> slot, uint field) => _field.Finish(slot, field);

    public JsonValue? ToJsonMember(T? v) => _field.ToJsonMember(v);

    public T? ReadJsonMember(JsonValue? v, int depth) => _field.ReadJsonMember(v, depth);
}

/// <summary>A type argument that is an optional reference type: <c>Page&lt;Money?&gt;</c>.</summary>
public sealed class OptArgRef<T>(ICodec<T> codec) : IArg<T?>
    where T : class
{
    private readonly OptItemRef<T> _item = new(codec);
    private readonly OptRef<T> _field = new(codec);

    public WireType Wire => WireType.Len;

    public bool AcceptsNull => true;

    public void Write(CxwWriter w, T? v) => _item.Write(w, v);

    public T? Read(CxwReader r) => _item.Read(r);

    public JsonValue ToJson(T? v) => _item.ToJson(v);

    public T? ReadJson(JsonValue v, int depth) => _item.ReadJson(v, depth);

    public void WriteField(CxwWriter w, uint field, T? v) => _field.WriteField(w, field, v);

    public void ReadField(CxwReader r, uint field, WireType wire, ref Slot<T?> slot) =>
        _field.ReadField(r, field, wire, ref slot);

    public T? Finish(Slot<T?> slot, uint field) => _field.Finish(slot, field);

    public JsonValue? ToJsonMember(T? v) => _field.ToJsonMember(v);

    public T? ReadJsonMember(JsonValue? v, int depth) => _field.ReadJsonMember(v, depth);
}

/// <summary>A type argument that is a list or a map: <c>Pair&lt;int32, list&lt;text&gt;&gt;</c>.</summary>
public sealed class CollArg<T>(IField<T> field) : IArg<T>
{
    private readonly Wrap<T> _item = new(field);

    public WireType Wire => WireType.Len;

    public void Write(CxwWriter w, T v) => _item.Write(w, v);

    public T Read(CxwReader r) => _item.Read(r);

    public JsonValue ToJson(T v) => _item.ToJson(v);

    public T ReadJson(JsonValue v, int depth) => _item.ReadJson(v, depth);

    public void WriteField(CxwWriter w, uint f, T v) => field.WriteField(w, f, v);

    public void ReadField(CxwReader r, uint f, WireType wire, ref Slot<T> slot) =>
        field.ReadField(r, f, wire, ref slot);

    public T Finish(Slot<T> slot, uint f) => field.Finish(slot, f);

    public JsonValue? ToJsonMember(T v) => field.ToJsonMember(v);

    public T ReadJsonMember(JsonValue? v, int depth) => field.ReadJsonMember(v, depth);
}

/// <summary>A type argument that is an optional list or map: <c>Page&lt;list&lt;text&gt;?&gt;</c>.</summary>
public sealed class OptCollArg<T>(IField<T> field) : IArg<T?>
    where T : class
{
    private readonly OptItemRef<T> _item = new(new Wrap<T>(field));
    private readonly OptColl<T> _field = new(field);

    public WireType Wire => WireType.Len;

    public bool AcceptsNull => true;

    public void Write(CxwWriter w, T? v) => _item.Write(w, v);

    public T? Read(CxwReader r) => _item.Read(r);

    public JsonValue ToJson(T? v) => _item.ToJson(v);

    public T? ReadJson(JsonValue v, int depth) => _item.ReadJson(v, depth);

    public void WriteField(CxwWriter w, uint f, T? v) => _field.WriteField(w, f, v);

    public void ReadField(CxwReader r, uint f, WireType wire, ref Slot<T?> slot) =>
        _field.ReadField(r, f, wire, ref slot);

    public T? Finish(Slot<T?> slot, uint f) => _field.Finish(slot, f);

    public JsonValue? ToJsonMember(T? v) => _field.ToJsonMember(v);

    public T? ReadJsonMember(JsonValue? v, int depth) => _field.ReadJsonMember(v, depth);
}

// ---------------------------------------------------------------------------------------------------------------
// Enums

/// <summary>
/// An enum as a value: its number, as a VARINT; its lower snake case name in JSON. The generated code gives the table
/// of each enum's values, numbers and names.
/// </summary>
public sealed class EnumCodec<E> : ICodec<E>
    where E : struct, Enum
{
    private readonly Dictionary<E, (ulong Number, string Name)> _byValue = [];
    private readonly Dictionary<ulong, E> _byNumber = [];
    private readonly Dictionary<string, E> _byName = new(StringComparer.Ordinal);

    public EnumCodec(params (E Value, ulong Number, string Name)[] values)
    {
        foreach (var (v, n, s) in values)
        {
            _byValue.Add(v, (n, s));
            _byNumber.Add(n, v);
            _byName.Add(s, v);
        }
    }

    public WireType Wire => WireType.Varint;

    public bool IsEnum => true;

    private (ulong Number, string Name) Of(E v) =>
        _byValue.TryGetValue(v, out var x)
            ? x
            : throw new WireException(WireCode.UnknownEnum, $"{typeof(E).Name} value {v} is not in the contract");

    public void Write(CxwWriter w, E v) => w.Varint(Of(v).Number);

    public E Read(CxwReader r)
    {
        var n = r.Varint();
        if (n == 0)
        {
            throw r.Error(WireCode.OutOfRange, "0 is not an enum value");
        }

        return _byNumber.TryGetValue(n, out var v) ? v : throw r.Error(WireCode.UnknownEnum, $"enum value {n} is unknown");
    }

    public JsonValue ToJson(E v) => JsonValue.Str(Of(v).Name);

    public E ReadJson(JsonValue v, int depth)
    {
        var s = WireCodec.Str(v, "an enum name");
        return _byName.TryGetValue(s, out var e)
            ? e
            : throw new WireException(WireCode.UnknownEnum, $"enum name `{s}` is unknown");
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Replies (wiki ARCH-RPC-Format, "Replies")

/// <summary>The value of a method with <c>! E</c>: the value, or the contract error.</summary>
public readonly struct Reply<T, E>
{
    private Reply(bool isError, T value, E error)
    {
        IsError = isError;
        Value = value;
        Error = error;
    }

    public bool IsError { get; }

    public T Value { get; }

    public E Error { get; }

    public static Reply<T, E> Ok(T value) => new(false, value, default!);

    public static Reply<T, E> Fail(E error) => new(true, default!, error);
}

/// <summary>The value of a stream head that carries no value.</summary>
public readonly struct Unit
{
}

/// <summary>
/// The reply of <c>-&gt; T</c> or <c>-&gt; T?</c>: an implicit record whose field 1 is the value, with the field rules
/// of <paramref name="field"/>. In JSON it is the value itself, or <c>null</c> for an absent optional result.
/// </summary>
public sealed class ValueReply<T>(IField<T> field) : IRecordCodec<T>
{
    public void WriteBody(CxwWriter w, T v) => field.WriteField(w, 1, v);

    public T ReadBody(CxwReader r)
    {
        var slot = default(Slot<T>);
        while (r.NextField() is (var n, var wt))
        {
            if (n == 1)
            {
                field.ReadField(r, 1, wt, ref slot);
            }
            else
            {
                r.Skip(wt);
            }
        }

        try
        {
            return field.Finish(slot, 1);
        }
        catch (WireException e)
        {
            throw e.Within("reply");
        }
    }

    public JsonValue ToJson(T v) => field.ToJsonMember(v) ?? JsonValue.Null;

    public T ReadJson(JsonValue v, int depth) => field.ReadJsonMember(v, depth);
}

/// <summary>
/// The reply of <c>-&gt; T ! E</c>: exactly one of field 1 (the value, with the field rules of
/// <paramref name="value"/>) and field 2 (the error, a record or enum). With neither, a list or map result is the
/// empty one (decision 30) and anything else is <c>bad-reply</c>.
/// </summary>
public sealed class ResultReply<T, E>(IField<T> value, ICodec<E> error) : IRecordCodec<Reply<T, E>>
{
    private readonly Req<E> _error = new(error);

    /// <summary>The JSON of the error, for the debug mode's problem details <c>error</c> member.</summary>
    public JsonValue ErrorJson(E e) => error.ToJson(e);

    public void WriteBody(CxwWriter w, Reply<T, E> v)
    {
        if (v.IsError)
        {
            _error.WriteField(w, 2, v.Error);
        }
        else
        {
            value.WriteField(w, 1, v.Value);
        }
    }

    public Reply<T, E> ReadBody(CxwReader r)
    {
        var val = default(Slot<T>);
        var err = default(Slot<E>);
        while (r.NextField() is (var n, var wt))
        {
            switch (n)
            {
                case 1: value.ReadField(r, 1, wt, ref val); break;
                case 2: _error.ReadField(r, 2, wt, ref err); break;
                default: r.Skip(wt); break;
            }
        }

        if (val.Has && err.Has)
        {
            throw r.Error(WireCode.BadReply, "a reply has both a value and an error");
        }

        if (err.Has)
        {
            return Reply<T, E>.Fail(err.Value);
        }

        try
        {
            return Reply<T, E>.Ok(value.Finish(val, 1));
        }
        catch (WireException)
        {
            throw r.Error(WireCode.BadReply, "a reply has neither a value nor an error");
        }
    }

    /// <summary>The value's JSON for a success, or <c>{"error": ...}</c> for an error.</summary>
    public JsonValue ToJson(Reply<T, E> v) => v.IsError
        ? JsonValue.Object([new("error", error.ToJson(v.Error))])
        : value.ToJsonMember(v.Value) ?? JsonValue.Null;

    /// <summary>Reads a success's JSON.</summary>
    public Reply<T, E> ReadJson(JsonValue v, int depth) => Reply<T, E>.Ok(value.ReadJsonMember(v, depth));
}

/// <summary>
/// The head message of a server-streaming method with <c>! E</c> (decision 36): success, the empty record, when the
/// call succeeded and its items follow, or the error, field 2, as the call's only message. Any other field is
/// skipped. The JSON debug mode has no streaming calls, so the head has no JSON.
/// </summary>
public sealed class StreamHead<E>(ICodec<E> error) : IRecordCodec<Reply<Unit, E>>
{
    private readonly Req<E> _error = new(error);

    public void WriteBody(CxwWriter w, Reply<Unit, E> v)
    {
        if (v.IsError)
        {
            _error.WriteField(w, 2, v.Error);
        }
    }

    public Reply<Unit, E> ReadBody(CxwReader r)
    {
        var err = default(Slot<E>);
        while (r.NextField() is (var n, var wt))
        {
            if (n == 2)
            {
                _error.ReadField(r, 2, wt, ref err);
            }
            else
            {
                r.Skip(wt);
            }
        }

        return err.Has ? Reply<Unit, E>.Fail(err.Value) : Reply<Unit, E>.Ok(default);
    }

    public JsonValue ToJson(Reply<Unit, E> v) =>
        throw new WireException(WireCode.WrongType, "a stream head has no JSON: the JSON debug mode is unary only");

    public Reply<Unit, E> ReadJson(JsonValue v, int depth) =>
        throw new WireException(WireCode.WrongType, "a stream head has no JSON: the JSON debug mode is unary only");
}

/// <summary>Strict UTF-8, which refuses what is not Unicode text.</summary>
internal static class StrictUtf8
{
    public static readonly UTF8Encoding Encoding = new(encoderShouldEmitUTF8Identifier: false, throwOnInvalidBytes: true);
}
