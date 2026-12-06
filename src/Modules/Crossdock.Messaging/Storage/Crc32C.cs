using System.Buffers.Binary;
using System.Numerics;

namespace Crossdock.Messaging.Storage;

/// <summary>
/// CRC32C (Castagnoli, reflected polynomial 0x82F63B78), the checksum of Kafka's record batch v2.
/// Uses <see cref="BitOperations.Crc32C(uint, ulong)"/>, which runs the SSE4.2 or ARMv8 CRC32C instruction when the CPU
/// has it and a software table otherwise. Checked against the RFC 3720 test vectors.
/// </summary>
internal static class Crc32C
{
    /// <summary>The CRC32C of <paramref name="data"/>.</summary>
    public static uint Compute(ReadOnlySpan<byte> data) => Append(0, data);

    /// <summary>Continues a CRC: <c>Append(Compute(a), b) == Compute(a + b)</c>.</summary>
    public static uint Append(uint crc, ReadOnlySpan<byte> data)
    {
        var state = ~crc;
        while (data.Length >= sizeof(ulong))
        {
            state = BitOperations.Crc32C(state, BinaryPrimitives.ReadUInt64LittleEndian(data));
            data = data[sizeof(ulong)..];
        }

        if (data.Length >= sizeof(uint))
        {
            state = BitOperations.Crc32C(state, BinaryPrimitives.ReadUInt32LittleEndian(data));
            data = data[sizeof(uint)..];
        }

        foreach (var b in data)
            state = BitOperations.Crc32C(state, b);

        return ~state;
    }
}
