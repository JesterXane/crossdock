using System.Buffers.Binary;

namespace Crossdock.Rpc;

/// <summary>A wire type that cxw uses. Protocol Buffers' groups (3 and 4) and the unassigned 6 and 7 are refused.</summary>
public enum WireType : byte
{
    Varint = 0,
    I64 = 1,
    Len = 2,
    I32 = 5,
}

/// <summary>
/// The cxw primitives' limits and helpers (wiki ARCH-RPC-Format, "The cxw encoding"); a port of Rust's
/// <c>arch_wire::cxw</c>.
/// </summary>
public static class Cxw
{
    /// <summary>The deepest nesting of records, implicit records and map entries; the message is depth 1.</summary>
    public const int MaxDepth = 64;

    /// <summary>The most items in one list or map.</summary>
    public const int MaxItems = 1 << 20;

    /// <summary>The largest field number a tag may carry (2^29 − 1, Protocol Buffers' largest).</summary>
    public const uint MaxField = (1u << 29) - 1;

    /// <summary>Whether a list of values of this wire type is packed.</summary>
    public static bool Packs(this WireType wire) => wire != WireType.Len;

    public static string Name(this WireType wire) => wire switch
    {
        WireType.Varint => "VARINT",
        WireType.I64 => "I64",
        WireType.Len => "LEN",
        _ => "I32",
    };

    /// <summary>ZigZag: <c>(n &lt;&lt; 1) ^ (n &gt;&gt; 63)</c>, as Protocol Buffers' <c>sint64</c>.</summary>
    public static ulong ZigZag(long n) => (ulong)((n << 1) ^ (n >> 63));

    /// <summary>The inverse of <see cref="ZigZag"/>.</summary>
    public static long UnZigZag(ulong v) => (long)(v >> 1) ^ -(long)(v & 1);
}

/// <summary>Appends cxw bytes.</summary>
public sealed class CxwWriter
{
    private byte[] _buf = new byte[64];
    private int _len;

    public int Length => _len;

    public byte[] ToArray() => _buf.AsSpan(0, _len).ToArray();

    public ReadOnlySpan<byte> Span => _buf.AsSpan(0, _len);

    private Span<byte> Grow(int n)
    {
        if (_len + n > _buf.Length)
        {
            Array.Resize(ref _buf, Math.Max(_buf.Length * 2, _len + n));
        }

        var s = _buf.AsSpan(_len, n);
        _len += n;
        return s;
    }

    /// <summary>An unsigned LEB128 varint, in its shortest form.</summary>
    public void Varint(ulong v)
    {
        while (v >= 0x80)
        {
            Grow(1)[0] = (byte)(v | 0x80);
            v >>= 7;
        }

        Grow(1)[0] = (byte)v;
    }

    /// <summary>Four bytes, little-endian.</summary>
    public void Fixed32(uint v) => BinaryPrimitives.WriteUInt32LittleEndian(Grow(4), v);

    /// <summary>Eight bytes, little-endian.</summary>
    public void Fixed64(ulong v) => BinaryPrimitives.WriteUInt64LittleEndian(Grow(8), v);

    /// <summary>A varint length, then the bytes.</summary>
    public void Bytes(ReadOnlySpan<byte> b)
    {
        Varint((ulong)b.Length);
        b.CopyTo(Grow(b.Length));
    }

    /// <summary>The tag <c>(field &lt;&lt; 3) | wire type</c>.</summary>
    public void Tag(uint field, WireType wire) => Varint(((ulong)field << 3) | (byte)wire);

    /// <summary>A <c>LEN</c> value whose content <paramref name="content"/> writes into a fresh writer.</summary>
    public void Nested(Action<CxwWriter> content)
    {
        var inner = new CxwWriter();
        content(inner);
        Bytes(inner.Span);
    }
}

/// <summary>
/// Reads cxw bytes, refusing anything the encoding doesn't allow. Offsets in errors count from the message start.
/// A class, so the codecs can pass it on and nest it without copies going stale.
/// </summary>
public sealed class CxwReader
{
    private readonly ReadOnlyMemory<byte> _buf;
    private int _pos;

    /// <summary>The offset of the buffer's first byte in the message.</summary>
    private readonly int _origin;

    /// <summary>A reader of one message, at depth 1.</summary>
    public CxwReader(ReadOnlyMemory<byte> buf)
        : this(buf, 0, 1)
    {
    }

    private CxwReader(ReadOnlyMemory<byte> buf, int origin, int depth)
    {
        _buf = buf;
        _origin = origin;
        Depth = depth;
    }

    /// <summary>The offset of the next byte in the message.</summary>
    public int Offset => _origin + _pos;

    public int Depth { get; }

    public bool AtEnd => _pos == _buf.Length;

    /// <summary>An error at the current offset.</summary>
    public WireException Error(WireCode code, string what) => new(code, $"{what} (at byte {Offset})");

    public ulong Varint()
    {
        var start = Offset;
        var span = _buf.Span;
        ulong v = 0;
        for (var i = 0; i < 10; i++)
        {
            if (_pos >= span.Length)
            {
                throw new WireException(WireCode.Truncated, $"the input ends inside a varint (at byte {start})");
            }

            var b = span[_pos++];
            if (i == 9 && b > 1)
            {
                throw new WireException(WireCode.BadVarint, $"a varint is more than 64 bits (at byte {start})");
            }

            v |= (ulong)(b & 0x7f) << (7 * i);
            if ((b & 0x80) == 0)
            {
                if (b == 0 && i > 0)
                {
                    throw new WireException(
                        WireCode.BadVarint, $"a varint is not in its shortest form (at byte {start})");
                }

                return v;
            }
        }

        throw new WireException(WireCode.BadVarint, $"a varint is longer than 10 bytes (at byte {start})");
    }

    private ReadOnlyMemory<byte> Take(int n, string what)
    {
        if (_buf.Length - _pos < n)
        {
            throw Error(WireCode.Truncated, $"the input ends inside {what}");
        }

        var s = _buf.Slice(_pos, n);
        _pos += n;
        return s;
    }

    public uint Fixed32() => BinaryPrimitives.ReadUInt32LittleEndian(Take(4, "an I32 value").Span);

    public ulong Fixed64() => BinaryPrimitives.ReadUInt64LittleEndian(Take(8, "an I64 value").Span);

    /// <summary>A <c>LEN</c> value's bytes, and their offset in the message.</summary>
    public (ReadOnlyMemory<byte> Bytes, int At) LenBytes()
    {
        var len = Varint();
        var at = Offset;
        if ((ulong)(_buf.Length - _pos) < len)
        {
            throw Error(WireCode.Truncated, $"a LEN of {len} bytes is longer than the bytes left");
        }

        return (Take((int)len, "a LEN value"), at);
    }

    /// <summary>A reader of a <c>LEN</c> value that holds a record, implicit record or map entry: one level deeper.</summary>
    public CxwReader Nested()
    {
        var (buf, origin) = LenBytes();
        if (Depth >= Cxw.MaxDepth)
        {
            throw new WireException(
                WireCode.TooDeep, $"records are nested more than {Cxw.MaxDepth} deep (at byte {origin})");
        }

        return new CxwReader(buf, origin, Depth + 1);
    }

    /// <summary>A reader of a packed list's <c>LEN</c> value, at the same depth.</summary>
    public CxwReader Packed()
    {
        var (buf, origin) = LenBytes();
        return new CxwReader(buf, origin, Depth);
    }

    /// <summary>The next field's number and wire type, or null at the end of the record.</summary>
    public (uint Field, WireType Wire)? NextField()
    {
        if (AtEnd)
        {
            return null;
        }

        var at = Offset;
        var tag = Varint();
        var id = (byte)(tag & 7);
        if (id is not (0 or 1 or 2 or 5))
        {
            throw new WireException(WireCode.BadWireType, $"wire type {id} is not used by cxw (at byte {at})");
        }

        var field = tag >> 3;
        if (field == 0 || field > Cxw.MaxField)
        {
            throw new WireException(WireCode.BadTag, $"field number {field} is out of range (at byte {at})");
        }

        return ((uint)field, (WireType)id);
    }

    /// <summary>Skips a value of wire type <paramref name="wire"/>, which must still be well formed.</summary>
    public void Skip(WireType wire)
    {
        switch (wire)
        {
            case WireType.Varint: Varint(); break;
            case WireType.I64: Fixed64(); break;
            case WireType.I32: Fixed32(); break;
            default: LenBytes(); break;
        }
    }

    /// <summary>Refuses <paramref name="got"/> for a field whose type uses <paramref name="want"/>.</summary>
    public void Expect(uint field, WireType got, WireType want)
    {
        if (got != want)
        {
            throw Error(
                WireCode.WrongWireType, $"field {field} has wire type {got.Name()} where its type uses {want.Name()}");
        }
    }
}
