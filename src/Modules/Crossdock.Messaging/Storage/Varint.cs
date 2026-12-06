namespace Crossdock.Messaging.Storage;

/// <summary>
/// Zigzag variable-length integers, as in Kafka's record format (and Protocol Buffers' sint32/sint64):
/// 7 bits per byte, least significant group first, high bit set on every byte but the last.
/// </summary>
internal static class Varint
{
    public const int MaxIntBytes = 5;
    public const int MaxLongBytes = 10;

    public static int SizeOfInt(int value) => SizeOfUnsigned(ZigZag(value));

    public static int SizeOfLong(long value) => SizeOfUnsigned(ZigZag(value));

    public static int WriteInt(Span<byte> destination, int value) => WriteUnsigned(destination, ZigZag(value));

    public static int WriteLong(Span<byte> destination, long value) => WriteUnsigned(destination, ZigZag(value));

    /// <summary>Reads a zigzag varint of at most 5 bytes. False when the input ends early or the value is too long.</summary>
    public static bool TryReadInt(ReadOnlySpan<byte> source, out int value, out int bytesRead)
    {
        if (TryReadUnsigned(source, MaxIntBytes, out var raw, out bytesRead) && raw <= uint.MaxValue)
        {
            var u = (uint)raw;
            value = (int)(u >> 1) ^ -(int)(u & 1);
            return true;
        }

        value = 0;
        return false;
    }

    /// <summary>Reads a zigzag varlong of at most 10 bytes.</summary>
    public static bool TryReadLong(ReadOnlySpan<byte> source, out long value, out int bytesRead)
    {
        if (TryReadUnsigned(source, MaxLongBytes, out var raw, out bytesRead))
        {
            value = (long)(raw >> 1) ^ -(long)(raw & 1);
            return true;
        }

        value = 0;
        return false;
    }

    private static ulong ZigZag(int value) => (uint)((value << 1) ^ (value >> 31));

    private static ulong ZigZag(long value) => (ulong)((value << 1) ^ (value >> 63));

    private static int SizeOfUnsigned(ulong value)
    {
        var size = 1;
        while (value >= 0x80)
        {
            value >>= 7;
            size++;
        }

        return size;
    }

    private static int WriteUnsigned(Span<byte> destination, ulong value)
    {
        var i = 0;
        while (value >= 0x80)
        {
            destination[i++] = (byte)(value | 0x80);
            value >>= 7;
        }

        destination[i++] = (byte)value;
        return i;
    }

    private static bool TryReadUnsigned(ReadOnlySpan<byte> source, int maxBytes, out ulong value, out int bytesRead)
    {
        value = 0;
        var shift = 0;
        for (var i = 0; i < maxBytes && i < source.Length; i++)
        {
            var b = source[i];
            value |= (ulong)(b & 0x7F) << shift;
            if ((b & 0x80) == 0)
            {
                bytesRead = i + 1;
                return true;
            }

            shift += 7;
        }

        bytesRead = 0;
        value = 0;
        return false;
    }
}
