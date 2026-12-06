using System.Text;
using Crossdock.Messaging.Storage;

namespace Crossdock.Messaging.Tests;

/// <summary>CRC32C (Castagnoli) against the RFC 3720 (iSCSI) appendix B.4 test vectors and a bit-by-bit reference.</summary>
public class Crc32CTests
{
    public static TheoryData<string, byte[], uint> Vectors => new()
    {
        { "empty", [], 0x00000000 },
        { "123456789", Encoding.ASCII.GetBytes("123456789"), 0xE3069283 },
        { "32 bytes of zeros", new byte[32], 0x8A9136AA },
        { "32 bytes of 0xFF", Enumerable.Repeat((byte)0xFF, 32).ToArray(), 0x62A8AB43 },
        { "32 incrementing bytes", Enumerable.Range(0, 32).Select(i => (byte)i).ToArray(), 0x46DD794E },
        { "32 decrementing bytes", Enumerable.Range(0, 32).Select(i => (byte)(31 - i)).ToArray(), 0x113FDB5C },
        {
            "iSCSI read command PDU",
            [
                0x01, 0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                0x14, 0x00, 0x00, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x00, 0x14, 0x00, 0x00, 0x00, 0x18,
                0x28, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            ],
            0xD9963A56
        },
    };

    [Theory]
    [MemberData(nameof(Vectors))]
    public void Matches_the_published_test_vectors(string name, byte[] data, uint expected)
    {
        var actual = Crc32C.Compute(data);
        Assert.True(expected == actual, $"{name}: expected {expected:X8}, got {actual:X8}");
    }

    [Fact]
    public void Matches_a_bitwise_reference_for_many_lengths_and_alignments()
    {
        var random = new Random(156);
        var buffer = new byte[1100];
        random.NextBytes(buffer);
        for (var length = 0; length <= 1024; length += length < 40 ? 1 : 37)
        {
            for (var start = 0; start < 8; start++)
            {
                var data = buffer.AsSpan(start, length);
                Assert.Equal(Reference(data), Crc32C.Compute(data));
            }
        }
    }

    [Fact]
    public void Appending_continues_a_checksum()
    {
        var data = Encoding.ASCII.GetBytes("The quick brown fox jumps over the lazy dog");
        for (var split = 0; split <= data.Length; split++)
            Assert.Equal(Crc32C.Compute(data), Crc32C.Append(Crc32C.Compute(data.AsSpan(0, split)), data.AsSpan(split)));
    }

    private static uint Reference(ReadOnlySpan<byte> data)
    {
        var crc = 0xFFFFFFFFu;
        foreach (var b in data)
        {
            crc ^= b;
            for (var bit = 0; bit < 8; bit++)
                crc = (crc & 1) != 0 ? (crc >> 1) ^ 0x82F63B78u : crc >> 1;
        }

        return ~crc;
    }
}
