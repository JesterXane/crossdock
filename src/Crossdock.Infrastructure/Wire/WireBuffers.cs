using System.Buffers;
using System.Buffers.Binary;
using System.Text;

namespace Crossdock.Infrastructure.Wire;

/// <summary>Why bytes could not be read as a wire message (MSG 8).</summary>
public enum WireErrorCode
{
    /// <summary>The first byte is not a codec format version this code reads (only 1 exists).</summary>
    UnknownFormat,

    /// <summary>The bytes hold another type (their wire name differs from the one asked for).</summary>
    WrongType,

    /// <summary>The bytes hold a version of the type that this reader has no layout or upgrade for.</summary>
    UnsupportedVersion,

    /// <summary>The bytes end before the layout does.</summary>
    Truncated,

    /// <summary>Bytes are left after the last field.</summary>
    TrailingBytes,

    /// <summary>A field's bytes are not a valid value of its type (a bool that is not 0 or 1, bad UTF-8, an undefined enum value, an integer out of range, ...).</summary>
    InvalidValue,
}

/// <summary>An expected failure to read a wire message. Nothing was decoded when it is returned.</summary>
public sealed record WireError(WireErrorCode Code, string Message);

/// <summary>Thrown inside the codec when the bytes are wrong; the codec turns it into a <see cref="WireError"/>.</summary>
internal sealed class WireFormatException(WireErrorCode code, string message) : Exception(message)
{
    public WireErrorCode Code => code;
}

/// <summary>
/// Writes the primitive encodings of the wire format v1: unsigned LEB128 varints for lengths and counts, zigzag LEB128 for
/// signed integers, big-endian fixed-width values, and length-prefixed bytes and UTF-8.
/// </summary>
public sealed class WireWriter
{
    private readonly ArrayBufferWriter<byte> _buffer;

    public WireWriter(int initialCapacity = 256) => _buffer = new ArrayBufferWriter<byte>(Math.Max(16, initialCapacity));

    public int Length => _buffer.WrittenCount;

    public byte[] ToArray() => _buffer.WrittenSpan.ToArray();

    public ReadOnlySpan<byte> WrittenSpan => _buffer.WrittenSpan;

    public void WriteByte(byte value)
    {
        _buffer.GetSpan(1)[0] = value;
        _buffer.Advance(1);
    }

    /// <summary>Unsigned LEB128: 7 bits per byte, low bits first, the high bit set on every byte but the last.</summary>
    public void WriteVarUInt(ulong value)
    {
        var span = _buffer.GetSpan(10);
        var i = 0;
        while (value >= 0x80)
        {
            span[i++] = (byte)(value | 0x80);
            value >>= 7;
        }

        span[i++] = (byte)value;
        _buffer.Advance(i);
    }

    /// <summary>Zigzag (0, -1, 1, -2, ... become 0, 1, 2, 3, ...) then unsigned LEB128.</summary>
    public void WriteVarInt(long value) => WriteVarUInt((ulong)((value << 1) ^ (value >> 63)));

    public void WriteUInt16BigEndian(ushort value)
    {
        BinaryPrimitives.WriteUInt16BigEndian(_buffer.GetSpan(2), value);
        _buffer.Advance(2);
    }

    public void WriteInt32BigEndian(int value)
    {
        BinaryPrimitives.WriteInt32BigEndian(_buffer.GetSpan(4), value);
        _buffer.Advance(4);
    }

    public void WriteDoubleBigEndian(double value)
    {
        BinaryPrimitives.WriteDoubleBigEndian(_buffer.GetSpan(8), value);
        _buffer.Advance(8);
    }

    /// <summary>A Guid's 16 bytes in RFC 9562 order (big-endian).</summary>
    public void WriteGuid(Guid value)
    {
        if (!value.TryWriteBytes(_buffer.GetSpan(16), bigEndian: true, out _))
            throw new InvalidOperationException("A Guid is 16 bytes.");
        _buffer.Advance(16);
    }

    /// <summary>A varint length, then the bytes.</summary>
    public void WriteBytes(ReadOnlySpan<byte> value)
    {
        WriteVarUInt((ulong)value.Length);
        value.CopyTo(_buffer.GetSpan(value.Length));
        _buffer.Advance(value.Length);
    }

    /// <summary>A varint byte length, then the UTF-8 bytes.</summary>
    public void WriteString(string value)
    {
        var count = WireText.Utf8.GetByteCount(value);
        WriteVarUInt((ulong)count);
        var written = WireText.Utf8.GetBytes(value, _buffer.GetSpan(count));
        _buffer.Advance(written);
    }
}

/// <summary>Reads what <see cref="WireWriter"/> writes; every read checks the bytes and throws <see cref="WireFormatException"/> when they are wrong.</summary>
public ref struct WireReader(ReadOnlySpan<byte> bytes)
{
    private readonly ReadOnlySpan<byte> _bytes = bytes;
    private int _position;

    public readonly int Position => _position;

    public readonly int Remaining => _bytes.Length - _position;

    public byte ReadByte()
    {
        Need(1);
        return _bytes[_position++];
    }

    public ulong ReadVarUInt()
    {
        ulong result = 0;
        for (var shift = 0; shift < 64; shift += 7)
        {
            var b = ReadByte();
            if (shift == 63 && b > 1)
                throw new WireFormatException(WireErrorCode.InvalidValue, "A varint is longer than 64 bits.");
            result |= (ulong)(b & 0x7F) << shift;
            if (b < 0x80)
            {
                // Canonical form only: a last byte of 0 after the first (for example 80 00) adds nothing, so the same
                // value would have two encodings.
                if (b == 0 && shift > 0)
                    throw new WireFormatException(WireErrorCode.InvalidValue, "A varint is not in its shortest form.");
                return result;
            }
        }

        throw new WireFormatException(WireErrorCode.InvalidValue, "A varint is longer than 10 bytes.");
    }

    public long ReadVarInt()
    {
        var raw = ReadVarUInt();
        return (long)(raw >> 1) ^ -(long)(raw & 1);
    }

    public ushort ReadUInt16BigEndian()
    {
        Need(2);
        var value = BinaryPrimitives.ReadUInt16BigEndian(_bytes[_position..]);
        _position += 2;
        return value;
    }

    public int ReadInt32BigEndian()
    {
        Need(4);
        var value = BinaryPrimitives.ReadInt32BigEndian(_bytes[_position..]);
        _position += 4;
        return value;
    }

    public double ReadDoubleBigEndian()
    {
        Need(8);
        var value = BinaryPrimitives.ReadDoubleBigEndian(_bytes[_position..]);
        _position += 8;
        return value;
    }

    public Guid ReadGuid()
    {
        Need(16);
        var value = new Guid(_bytes.Slice(_position, 16), bigEndian: true);
        _position += 16;
        return value;
    }

    /// <summary>A varint length, then that many bytes (a slice of the input).</summary>
    public ReadOnlySpan<byte> ReadBytes()
    {
        var length = ReadLength();
        var slice = _bytes.Slice(_position, length);
        _position += length;
        return slice;
    }

    public string ReadString()
    {
        var bytes = ReadBytes();
        try
        {
            return WireText.Utf8.GetString(bytes);
        }
        catch (DecoderFallbackException e)
        {
            throw new WireFormatException(WireErrorCode.InvalidValue, "A string is not valid UTF-8: " + e.Message);
        }
    }

    /// <summary>A varint count or length, checked against the bytes left (each item takes at least one byte).</summary>
    public int ReadLength()
    {
        var length = ReadVarUInt();
        if (length > (ulong)Remaining)
            throw new WireFormatException(WireErrorCode.Truncated, $"A length of {length} is more than the {Remaining} bytes left.");
        return (int)length;
    }

    private readonly void Need(int count)
    {
        if (Remaining < count)
            throw new WireFormatException(WireErrorCode.Truncated, $"{count} more bytes were expected at byte {_position}; {Remaining} are left.");
    }
}

/// <summary>Strict UTF-8: no byte order mark, and invalid bytes throw instead of becoming U+FFFD.</summary>
internal static class WireText
{
    public static readonly UTF8Encoding Utf8 = new(encoderShouldEmitUTF8Identifier: false, throwOnInvalidBytes: true);
}
