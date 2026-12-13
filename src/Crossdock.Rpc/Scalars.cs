using System.Globalization;
using System.Text;

namespace Crossdock.Rpc;

// The scalar codecs (wiki ARCH-RPC-Format, "The cxw encoding" and "JSON mapping"), each a port of the codec of the
// same name in Rust's `arch_wire::codec`. Each has one shared instance, `Instance`, except DecimalCodec, which carries
// its precision and scale.

/// <summary>The helpers the scalar codecs share.</summary>
internal static class ScalarRules
{
    /// <summary>A JSON number that must be an integer: <c>out-of-range</c> with a fraction or exponent, or outside the range.</summary>
    public static Int128 JsonInt(JsonValue v, Int128 min, Int128 max)
    {
        if (v.Kind != JsonKind.Number)
        {
            throw WireCodec.WrongType("a number", v);
        }

        return IntText(v.AsNumberText, min, max);
    }

    public static Int128 IntText(string s, Int128 min, Int128 max)
    {
        var digits = s.StartsWith('-') ? s[1..] : s;
        if (digits.Length == 0 || !digits.All(char.IsAsciiDigit))
        {
            throw new WireException(WireCode.OutOfRange, $"{s} is not an integer");
        }

        if (Int128.TryParse(s, NumberStyles.AllowLeadingSign, CultureInfo.InvariantCulture, out var v)
            && v >= min && v <= max)
        {
            return v;
        }

        throw new WireException(WireCode.OutOfRange, $"{s} is out of range");
    }

    /// <summary>A 64-bit integer's JSON: a string of digits (<c>bad-format</c> if not plain), or a number.</summary>
    public static Int128 JsonInt64(JsonValue v, Int128 min, Int128 max)
    {
        switch (v.Kind)
        {
            case JsonKind.Number:
                return JsonInt(v, min, max);
            case JsonKind.String:
            {
                var s = v.AsString;
                var digits = s.StartsWith('-') ? s[1..] : s;
                var plain = digits.Length > 0 && digits.All(char.IsAsciiDigit)
                    && (digits == "0" || digits[0] != '0') && s != "-0";
                if (!plain)
                {
                    throw new WireException(WireCode.BadFormat, $"`{s}` is not a plain integer");
                }

                return IntText(s, min, max);
            }

            default:
                throw WireCodec.WrongType("a string of digits", v);
        }
    }

    public static long SignedKey(string s, long min, long max)
    {
        var n = WireText.ParseI64(s) ?? throw new WireException(WireCode.BadFormat, $"`{s}` is not an integer key");
        return n >= min && n <= max ? n : throw new WireException(WireCode.OutOfRange, $"key {s} is out of range");
    }

    public static ulong UnsignedKey(string s, ulong max)
    {
        var n = WireText.ParseU64(s) ?? throw new WireException(WireCode.BadFormat, $"`{s}` is not an integer key");
        return n <= max ? n : throw new WireException(WireCode.OutOfRange, $"key {s} is out of range");
    }

    public static long Signed(CxwReader r, long min, long max)
    {
        var n = Cxw.UnZigZag(r.Varint());
        return n >= min && n <= max ? n : throw r.Error(WireCode.OutOfRange, $"{n} is out of range");
    }

    public static ulong Unsigned(CxwReader r, ulong max)
    {
        var n = r.Varint();
        return n <= max ? n : throw r.Error(WireCode.OutOfRange, $"{n} is out of range");
    }

    public static string Inv(long v) => v.ToString(CultureInfo.InvariantCulture);

    public static string Inv(ulong v) => v.ToString(CultureInfo.InvariantCulture);

    /// <summary>
    /// The quiet NaN Rust's <c>f64::NAN</c> is, 0x7FF8000000000000. .NET's <c>double.NaN</c> has the sign bit set
    /// (0xFFF8000000000000), so a NaN read from JSON would write other bytes than the Rust codec writes.
    /// </summary>
    public static readonly double F64NaN = BitConverter.Int64BitsToDouble(0x7FF8000000000000);

    /// <summary>The quiet NaN Rust's <c>f32::NAN</c> is, 0x7FC00000.</summary>
    public static readonly float F32NaN = BitConverter.Int32BitsToSingle(0x7FC00000);

    /// <summary>A float's JSON: a number, or <c>"NaN"</c>, <c>"Infinity"</c>, <c>"-Infinity"</c>.</summary>
    public static JsonValue FloatJson(string text, bool nan, bool inf, bool negative) =>
        nan ? JsonValue.Str("NaN")
        : inf ? JsonValue.Str(negative ? "-Infinity" : "Infinity")
        : JsonValue.NumberText(text);

    public static T FloatFromJson<T>(JsonValue v, Func<string, T?> parse, T nan, T inf, T negInf)
        where T : struct
    {
        switch (v.Kind)
        {
            case JsonKind.Number:
                return parse(v.AsNumberText)
                    ?? throw new WireException(WireCode.OutOfRange, $"{v.AsNumberText} is out of range");
            case JsonKind.String:
                return v.AsString switch
                {
                    "NaN" => nan,
                    "Infinity" => inf,
                    "-Infinity" => negInf,
                    var s => throw new WireException(WireCode.BadFormat, $"`{s}` is not NaN, Infinity or -Infinity"),
                };
            default:
                throw WireCodec.WrongType("a number", v);
        }
    }
}

/// <summary><c>boolean</c>.</summary>
public sealed class BooleanCodec : IKeyCodec<bool>
{
    public static readonly BooleanCodec Instance = new();

    public WireType Wire => WireType.Varint;

    public void Write(CxwWriter w, bool v) => w.Varint(v ? 1UL : 0UL);

    public bool Read(CxwReader r) => r.Varint() switch
    {
        0 => false,
        1 => true,
        var n => throw r.Error(WireCode.OutOfRange, $"{n} is not a boolean"),
    };

    public JsonValue ToJson(bool v) => JsonValue.Bool(v);

    public bool ReadJson(JsonValue v, int depth) =>
        v.Kind == JsonKind.Bool ? v.AsBool : throw WireCodec.WrongType("a boolean", v);

    public string KeyText(bool k) => k ? "true" : "false";

    public bool ParseKey(string s) => s switch
    {
        "true" => true,
        "false" => false,
        _ => throw new WireException(WireCode.BadFormat, $"`{s}` is not a boolean key"),
    };

    public int CompareKeys(bool a, bool b) => a.CompareTo(b);
}

/// <summary><c>int8</c>.</summary>
public sealed class Int8Codec : IKeyCodec<sbyte>
{
    public static readonly Int8Codec Instance = new();

    public WireType Wire => WireType.Varint;

    public void Write(CxwWriter w, sbyte v) => w.Varint(Cxw.ZigZag(v));

    public sbyte Read(CxwReader r) => (sbyte)ScalarRules.Signed(r, sbyte.MinValue, sbyte.MaxValue);

    public JsonValue ToJson(sbyte v) => JsonValue.Number(v);

    public sbyte ReadJson(JsonValue v, int depth) => (sbyte)ScalarRules.JsonInt(v, sbyte.MinValue, sbyte.MaxValue);

    public string KeyText(sbyte k) => ScalarRules.Inv(k);

    public sbyte ParseKey(string s) => (sbyte)ScalarRules.SignedKey(s, sbyte.MinValue, sbyte.MaxValue);

    public int CompareKeys(sbyte a, sbyte b) => a.CompareTo(b);
}

/// <summary><c>int16</c>.</summary>
public sealed class Int16Codec : IKeyCodec<short>
{
    public static readonly Int16Codec Instance = new();

    public WireType Wire => WireType.Varint;

    public void Write(CxwWriter w, short v) => w.Varint(Cxw.ZigZag(v));

    public short Read(CxwReader r) => (short)ScalarRules.Signed(r, short.MinValue, short.MaxValue);

    public JsonValue ToJson(short v) => JsonValue.Number(v);

    public short ReadJson(JsonValue v, int depth) => (short)ScalarRules.JsonInt(v, short.MinValue, short.MaxValue);

    public string KeyText(short k) => ScalarRules.Inv(k);

    public short ParseKey(string s) => (short)ScalarRules.SignedKey(s, short.MinValue, short.MaxValue);

    public int CompareKeys(short a, short b) => a.CompareTo(b);
}

/// <summary><c>int32</c>.</summary>
public sealed class Int32Codec : IKeyCodec<int>
{
    public static readonly Int32Codec Instance = new();

    public WireType Wire => WireType.Varint;

    public void Write(CxwWriter w, int v) => w.Varint(Cxw.ZigZag(v));

    public int Read(CxwReader r) => (int)ScalarRules.Signed(r, int.MinValue, int.MaxValue);

    public JsonValue ToJson(int v) => JsonValue.Number(v);

    public int ReadJson(JsonValue v, int depth) => (int)ScalarRules.JsonInt(v, int.MinValue, int.MaxValue);

    public string KeyText(int k) => ScalarRules.Inv(k);

    public int ParseKey(string s) => (int)ScalarRules.SignedKey(s, int.MinValue, int.MaxValue);

    public int CompareKeys(int a, int b) => a.CompareTo(b);
}

/// <summary><c>uint8</c>.</summary>
public sealed class UInt8Codec : IKeyCodec<byte>
{
    public static readonly UInt8Codec Instance = new();

    public WireType Wire => WireType.Varint;

    public void Write(CxwWriter w, byte v) => w.Varint(v);

    public byte Read(CxwReader r) => (byte)ScalarRules.Unsigned(r, byte.MaxValue);

    public JsonValue ToJson(byte v) => JsonValue.Number((ulong)v);

    public byte ReadJson(JsonValue v, int depth) => (byte)ScalarRules.JsonInt(v, 0, byte.MaxValue);

    public string KeyText(byte k) => ScalarRules.Inv((ulong)k);

    public byte ParseKey(string s) => (byte)ScalarRules.UnsignedKey(s, byte.MaxValue);

    public int CompareKeys(byte a, byte b) => a.CompareTo(b);
}

/// <summary><c>uint16</c>.</summary>
public sealed class UInt16Codec : IKeyCodec<ushort>
{
    public static readonly UInt16Codec Instance = new();

    public WireType Wire => WireType.Varint;

    public void Write(CxwWriter w, ushort v) => w.Varint(v);

    public ushort Read(CxwReader r) => (ushort)ScalarRules.Unsigned(r, ushort.MaxValue);

    public JsonValue ToJson(ushort v) => JsonValue.Number((ulong)v);

    public ushort ReadJson(JsonValue v, int depth) => (ushort)ScalarRules.JsonInt(v, 0, ushort.MaxValue);

    public string KeyText(ushort k) => ScalarRules.Inv((ulong)k);

    public ushort ParseKey(string s) => (ushort)ScalarRules.UnsignedKey(s, ushort.MaxValue);

    public int CompareKeys(ushort a, ushort b) => a.CompareTo(b);
}

/// <summary><c>uint32</c>.</summary>
public sealed class UInt32Codec : IKeyCodec<uint>
{
    public static readonly UInt32Codec Instance = new();

    public WireType Wire => WireType.Varint;

    public void Write(CxwWriter w, uint v) => w.Varint(v);

    public uint Read(CxwReader r) => (uint)ScalarRules.Unsigned(r, uint.MaxValue);

    public JsonValue ToJson(uint v) => JsonValue.Number((ulong)v);

    public uint ReadJson(JsonValue v, int depth) => (uint)ScalarRules.JsonInt(v, 0, uint.MaxValue);

    public string KeyText(uint k) => ScalarRules.Inv((ulong)k);

    public uint ParseKey(string s) => (uint)ScalarRules.UnsignedKey(s, uint.MaxValue);

    public int CompareKeys(uint a, uint b) => a.CompareTo(b);
}

/// <summary><c>int64</c>: ZigZag; a string of digits in JSON.</summary>
public sealed class Int64Codec : IKeyCodec<long>
{
    public static readonly Int64Codec Instance = new();

    public WireType Wire => WireType.Varint;

    public void Write(CxwWriter w, long v) => w.Varint(Cxw.ZigZag(v));

    public long Read(CxwReader r) => Cxw.UnZigZag(r.Varint());

    public JsonValue ToJson(long v) => JsonValue.Str(ScalarRules.Inv(v));

    public long ReadJson(JsonValue v, int depth) => (long)ScalarRules.JsonInt64(v, long.MinValue, long.MaxValue);

    public string KeyText(long k) => ScalarRules.Inv(k);

    public long ParseKey(string s) =>
        WireText.ParseI64(s) ?? throw new WireException(WireCode.BadFormat, $"`{s}` is not an int64 key");

    public int CompareKeys(long a, long b) => a.CompareTo(b);
}

/// <summary><c>uint64</c>; a string of digits in JSON.</summary>
public sealed class UInt64Codec : IKeyCodec<ulong>
{
    public static readonly UInt64Codec Instance = new();

    public WireType Wire => WireType.Varint;

    public void Write(CxwWriter w, ulong v) => w.Varint(v);

    public ulong Read(CxwReader r) => r.Varint();

    public JsonValue ToJson(ulong v) => JsonValue.Str(ScalarRules.Inv(v));

    public ulong ReadJson(JsonValue v, int depth) => (ulong)ScalarRules.JsonInt64(v, 0, ulong.MaxValue);

    public string KeyText(ulong k) => ScalarRules.Inv(k);

    public ulong ParseKey(string s) =>
        WireText.ParseU64(s) ?? throw new WireException(WireCode.BadFormat, $"`{s}` is not a uint64 key");

    public int CompareKeys(ulong a, ulong b) => a.CompareTo(b);
}

/// <summary><c>float32</c>: IEEE 754 binary32, every bit pattern kept.</summary>
public sealed class Float32Codec : ICodec<float>
{
    public static readonly Float32Codec Instance = new();

    public WireType Wire => WireType.I32;

    public void Write(CxwWriter w, float v) => w.Fixed32(BitConverter.SingleToUInt32Bits(v));

    public float Read(CxwReader r) => BitConverter.UInt32BitsToSingle(r.Fixed32());

    public JsonValue ToJson(float v) =>
        ScalarRules.FloatJson(float.IsFinite(v) ? WireText.F32Text(v) : string.Empty, float.IsNaN(v),
            float.IsInfinity(v), float.IsNegative(v));

    // .NET parses to the nearest float directly (IEEE 754-compliant since .NET Core 3.0), as Rust's `str::parse`.
    public float ReadJson(JsonValue v, int depth) => ScalarRules.FloatFromJson<float>(
        v,
        s => float.Parse(s, NumberStyles.Float, CultureInfo.InvariantCulture) is var x && float.IsFinite(x) ? x : null,
        ScalarRules.F32NaN, float.PositiveInfinity, float.NegativeInfinity);
}

/// <summary><c>float64</c>: IEEE 754 binary64, every bit pattern kept.</summary>
public sealed class Float64Codec : ICodec<double>
{
    public static readonly Float64Codec Instance = new();

    public WireType Wire => WireType.I64;

    public void Write(CxwWriter w, double v) => w.Fixed64(BitConverter.DoubleToUInt64Bits(v));

    public double Read(CxwReader r) => BitConverter.UInt64BitsToDouble(r.Fixed64());

    public JsonValue ToJson(double v) =>
        ScalarRules.FloatJson(double.IsFinite(v) ? WireText.F64Text(v) : string.Empty, double.IsNaN(v),
            double.IsInfinity(v), double.IsNegative(v));

    public double ReadJson(JsonValue v, int depth) => ScalarRules.FloatFromJson<double>(
        v,
        s => double.Parse(s, NumberStyles.Float, CultureInfo.InvariantCulture) is var x && double.IsFinite(x) ? x : null,
        ScalarRules.F64NaN, double.PositiveInfinity, double.NegativeInfinity);
}

/// <summary><c>text</c>: UTF-8.</summary>
public sealed class TextCodec : IKeyCodec<string>
{
    public static readonly TextCodec Instance = new();

    public WireType Wire => WireType.Len;

    public void Write(CxwWriter w, string v)
    {
        if (v is null)
        {
            throw WireCodec.Null();
        }

        byte[] bytes;
        try
        {
            bytes = StrictUtf8.Encoding.GetBytes(v);
        }
        catch (EncoderFallbackException)
        {
            throw new WireException(WireCode.BadUtf8, "text holds a lone surrogate, which is not Unicode text");
        }

        w.Bytes(bytes);
    }

    public string Read(CxwReader r)
    {
        var (b, at) = r.LenBytes();
        try
        {
            return StrictUtf8.Encoding.GetString(b.Span);
        }
        catch (DecoderFallbackException)
        {
            throw new WireException(WireCode.BadUtf8, $"text is not UTF-8 (at byte {at})");
        }
    }

    public JsonValue ToJson(string v) => v is null ? throw WireCodec.Null() : JsonValue.Str(v);

    public string ReadJson(JsonValue v, int depth) => WireCodec.Str(v, "a string");

    public string KeyText(string k) => k;

    public string ParseKey(string s) => s;

    /// <summary>By UTF-8 bytes, as Rust orders strings.</summary>
    public int CompareKeys(string a, string b)
    {
        var x = Encoding.UTF8.GetBytes(a);
        var y = Encoding.UTF8.GetBytes(b);
        return x.AsSpan().SequenceCompareTo(y);
    }
}

/// <summary><c>binary</c>; standard base64 with padding in JSON.</summary>
public sealed class BinaryCodec : ICodec<byte[]>
{
    public static readonly BinaryCodec Instance = new();

    public WireType Wire => WireType.Len;

    public void Write(CxwWriter w, byte[] v) => w.Bytes(v ?? throw WireCodec.Null());

    public byte[] Read(CxwReader r) => r.LenBytes().Bytes.ToArray();

    public JsonValue ToJson(byte[] v) => JsonValue.Str(WireText.Base64(v ?? throw WireCodec.Null()));

    public byte[] ReadJson(JsonValue v, int depth) =>
        WireText.ParseBase64(WireCodec.Str(v, "a base64 string"))
        ?? throw new WireException(WireCode.BadFormat, "not standard base64 with padding");
}

/// <summary><c>uuid</c>: 16 bytes in RFC 9562 order.</summary>
public sealed class UuidCodec : IKeyCodec<Guid>
{
    public static readonly UuidCodec Instance = new();

    public WireType Wire => WireType.Len;

    public void Write(CxwWriter w, Guid v) => w.Bytes(WireText.UuidBytes(v));

    public Guid Read(CxwReader r)
    {
        var (b, at) = r.LenBytes();
        return b.Length == 16
            ? WireText.UuidOf(b.Span)
            : throw new WireException(WireCode.BadUuid, $"a uuid of {b.Length} bytes (at byte {at})");
    }

    public JsonValue ToJson(Guid v) => JsonValue.Str(WireText.UuidText(v));

    public Guid ReadJson(JsonValue v, int depth) => ParseKey(WireCodec.Str(v, "a uuid string"));

    public string KeyText(Guid k) => WireText.UuidText(k);

    public Guid ParseKey(string s) =>
        WireText.ParseUuid(s) ?? throw new WireException(WireCode.BadFormat, $"`{s}` is not a hyphenated uuid");

    /// <summary>By the 16 bytes in RFC 9562 order, as Rust orders them; <see cref="Guid.CompareTo(Guid)"/> differs.</summary>
    public int CompareKeys(Guid a, Guid b) => WireText.UuidBytes(a).AsSpan().SequenceCompareTo(WireText.UuidBytes(b));
}

/// <summary><c>date</c>: days since 0001-01-01.</summary>
public sealed class DateCodec : IKeyCodec<DateOnly>
{
    public static readonly DateCodec Instance = new();

    public WireType Wire => WireType.Varint;

    public void Write(CxwWriter w, DateOnly v) => w.Varint((ulong)v.DayNumber);

    public DateOnly Read(CxwReader r)
    {
        var n = r.Varint();
        return n <= (ulong)DateOnly.MaxValue.DayNumber
            ? DateOnly.FromDayNumber((int)n)
            : throw r.Error(WireCode.OutOfRange, $"day {n} is after 9999-12-31");
    }

    public JsonValue ToJson(DateOnly v) => JsonValue.Str(KeyText(v));

    public DateOnly ReadJson(JsonValue v, int depth) => ParseKey(WireCodec.Str(v, "a date string"));

    public string KeyText(DateOnly k) => WireText.DateText(k);

    public DateOnly ParseKey(string s) =>
        WireText.ParseDate(s) ?? throw new WireException(WireCode.BadFormat, $"`{s}` is not a date YYYY-MM-DD");

    public int CompareKeys(DateOnly a, DateOnly b) => a.CompareTo(b);
}

/// <summary><c>time</c>: ticks since midnight.</summary>
public sealed class TimeCodec : ICodec<TimeOnly>
{
    public static readonly TimeCodec Instance = new();

    public WireType Wire => WireType.Varint;

    public void Write(CxwWriter w, TimeOnly v) => w.Varint((ulong)v.Ticks);

    public TimeOnly Read(CxwReader r)
    {
        var n = r.Varint();
        return n < (ulong)WireText.TicksPerDay
            ? new TimeOnly((long)n)
            : throw r.Error(WireCode.OutOfRange, $"{n} ticks is not a time of day");
    }

    public JsonValue ToJson(TimeOnly v) => JsonValue.Str(WireText.TimeText(v.Ticks));

    public TimeOnly ReadJson(JsonValue v, int depth)
    {
        var s = WireCodec.Str(v, "a time string");
        return WireText.ParseTime(s) is { } t
            ? new TimeOnly(t)
            : throw new WireException(WireCode.BadFormat, $"`{s}` is not a time hh:mm:ss");
    }
}

/// <summary><c>instant</c>: UTC ticks since 0001-01-01T00:00:00Z. A decoded instant has offset 0.</summary>
public sealed class InstantCodec : ICodec<DateTimeOffset>
{
    public static readonly InstantCodec Instance = new();

    public WireType Wire => WireType.Varint;

    public void Write(CxwWriter w, DateTimeOffset v) => w.Varint((ulong)v.UtcTicks);

    public DateTimeOffset Read(CxwReader r)
    {
        var n = r.Varint();
        return n <= WireText.MaxInstantTicks
            ? new DateTimeOffset((long)n, TimeSpan.Zero)
            : throw r.Error(WireCode.OutOfRange, $"{n} ticks is after 9999-12-31T23:59:59.9999999Z");
    }

    public JsonValue ToJson(DateTimeOffset v) => JsonValue.Str(WireText.InstantText(v.UtcTicks));

    public DateTimeOffset ReadJson(JsonValue v, int depth)
    {
        var s = WireCodec.Str(v, "an RFC 3339 string");
        return WireText.ParseInstant(s, out var t) switch
        {
            WireText.InstantTextError.None => new DateTimeOffset(t, TimeSpan.Zero),
            WireText.InstantTextError.Range => throw new WireException(WireCode.OutOfRange, $"`{s}` is out of range"),
            _ => throw new WireException(WireCode.BadFormat, $"`{s}` is not RFC 3339"),
        };
    }
}

/// <summary><c>duration</c>: ticks, ZigZag.</summary>
public sealed class DurationCodec : ICodec<TimeSpan>
{
    public static readonly DurationCodec Instance = new();

    public WireType Wire => WireType.Varint;

    public void Write(CxwWriter w, TimeSpan v) => w.Varint(Cxw.ZigZag(v.Ticks));

    public TimeSpan Read(CxwReader r) => new(Cxw.UnZigZag(r.Varint()));

    public JsonValue ToJson(TimeSpan v) => JsonValue.Str(WireText.DurationText(v.Ticks));

    public TimeSpan ReadJson(JsonValue v, int depth)
    {
        var s = WireCodec.Str(v, "a duration string");
        return WireText.ParseDuration(s, out var t) switch
        {
            WireText.DurationTextError.None => new TimeSpan(t),
            WireText.DurationTextError.Range => throw new WireException(WireCode.OutOfRange, $"`{s}` is out of range"),
            _ => throw new WireException(WireCode.BadFormat, $"`{s}` is not seconds `1.5s`"),
        };
    }
}

/// <summary>
/// <c>decimal(p, s)</c>: the unscaled value at scale s, ZigZag VARINT for p ≤ 18, else minimal big-endian two's
/// complement in a LEN. The C# value is <see cref="decimal"/>, which holds a 96-bit coefficient and a scale of at most
/// 28 (the IDL maps <c>decimal(p, s)</c> to it for p ≤ 28); a value that does not fit is <c>out-of-range</c>.
/// </summary>
public sealed class DecimalCodec(int precision, int scale) : ICodec<decimal>
{
    private static readonly UInt128 Max96 = (UInt128.One << 96) - 1;
    private readonly Int128 _limit = WireText.Pow10(precision);

    public WireType Wire => precision > 18 ? WireType.Len : WireType.Varint;

    /// <summary>The unscaled value at this scale; <c>out-of-range</c> if it has more fraction digits or 10^p or more.</summary>
    public Int128 Unscaled(decimal v)
    {
        Span<int> bits = stackalloc int[4];
        decimal.GetBits(v, bits);
        var coefficient = ((UInt128)(uint)bits[2] << 64) | ((UInt128)(uint)bits[1] << 32) | (uint)bits[0];
        var negative = bits[3] < 0;
        var e = (bits[3] >> 16) & 0xff;
        if (e > scale)
        {
            var div = (UInt128)WireText.Pow10(e - scale);
            if (coefficient % div != 0)
            {
                throw new WireException(
                    WireCode.OutOfRange, $"a decimal with more fraction digits than scale {scale}");
            }

            coefficient /= div;
        }
        else
        {
            try
            {
                coefficient = checked(coefficient * (UInt128)WireText.Pow10(scale - e));
            }
            catch (OverflowException)
            {
                throw new WireException(WireCode.OutOfRange, $"a decimal with more than {precision} digits");
            }
        }

        if (coefficient >= (UInt128)_limit)
        {
            throw new WireException(WireCode.OutOfRange, $"a decimal with more than {precision} digits");
        }

        return negative ? -(Int128)coefficient : (Int128)coefficient;
    }

    private decimal Value(Int128 unscaled)
    {
        var magnitude = unscaled < 0 ? (UInt128)(-(unscaled + 1)) + 1 : (UInt128)unscaled;
        if (magnitude >= (UInt128)_limit)
        {
            throw new WireException(WireCode.OutOfRange, $"a decimal with more than {precision} digits");
        }

        if (magnitude > Max96 || scale > 28)
        {
            throw new WireException(WireCode.OutOfRange, "a decimal that .NET's decimal cannot hold");
        }

        return new decimal((int)(uint)magnitude, (int)(uint)(magnitude >> 32), (int)(uint)(magnitude >> 64),
            unscaled < 0, (byte)scale);
    }

    /// <summary>
    /// The minimal big-endian two's complement bytes of <paramref name="v"/>: no leading 00 before a byte below 80, no
    /// leading FF before one of 80 or above.
    /// </summary>
    public static byte[] TwosComplement(Int128 v)
    {
        var b = new byte[16];
        var u = (UInt128)v;
        for (var i = 15; i >= 0; i--)
        {
            b[i] = (byte)u;
            u >>= 8;
        }

        var start = 0;
        while (start < 15)
        {
            var (x, next) = (b[start], b[start + 1]);
            if ((x == 0x00 && next < 0x80) || (x == 0xff && next >= 0x80))
            {
                start++;
            }
            else
            {
                break;
            }
        }

        return b[start..];
    }

    public void Write(CxwWriter w, decimal v)
    {
        var u = Unscaled(v);
        if (precision > 18)
        {
            w.Bytes(TwosComplement(u));
        }
        else
        {
            // p ≤ 18, so |u| < 10^18 fits a long.
            w.Varint(Cxw.ZigZag((long)u));
        }
    }

    public decimal Read(CxwReader r)
    {
        var at = r.Offset;
        Int128 u;
        if (precision > 18)
        {
            var (bytes, at2) = r.LenBytes();
            var b = bytes.Span;
            if (b.Length == 0
                || (b.Length > 1 && ((b[0] == 0x00 && b[1] < 0x80) || (b[0] == 0xff && b[1] >= 0x80))))
            {
                throw new WireException(
                    WireCode.BadDecimal, $"a decimal is empty or not minimal two's complement (at byte {at2})");
            }

            if (b.Length > 16)
            {
                throw new WireException(WireCode.OutOfRange, $"a decimal of {b.Length} bytes (at byte {at2})");
            }

            UInt128 x = b[0] >= 0x80 ? UInt128.MaxValue : UInt128.Zero;
            foreach (var by in b)
            {
                x = (x << 8) | by;
            }

            u = (Int128)x;
        }
        else
        {
            u = Cxw.UnZigZag(r.Varint());
        }

        try
        {
            return Value(u);
        }
        catch (WireException e)
        {
            throw new WireException(e.Code, $"{e.Detail} (at byte {at})");
        }
    }

    public JsonValue ToJson(decimal v) => JsonValue.Str(WireText.DecimalText(Unscaled(v), scale));

    public decimal ReadJson(JsonValue v, int depth)
    {
        var s = WireCodec.Str(v, "a decimal string");
        return WireText.ParseDecimal(s, precision, scale, out var u) switch
        {
            WireText.DecimalTextError.None => Value(u),
            WireText.DecimalTextError.Range => throw new WireException(WireCode.OutOfRange, $"`{s}` is out of range"),
            _ => throw new WireException(WireCode.BadFormat, $"`{s}` is not a decimal"),
        };
    }
}
