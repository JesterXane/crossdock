using Crossdock.Messaging.Storage;

namespace Crossdock.Messaging.Tests;

/// <summary>Zigzag varints, byte for byte as Kafka writes them.</summary>
public class VarintTests
{
    public static TheoryData<int, byte[]> IntEncodings => new()
    {
        { 0, [0x00] },
        { -1, [0x01] },
        { 1, [0x02] },
        { -2, [0x03] },
        { 63, [0x7E] },
        { -64, [0x7F] },
        { 64, [0x80, 0x01] },
        { 300, [0xD8, 0x04] },
        { int.MaxValue, [0xFE, 0xFF, 0xFF, 0xFF, 0x0F] },
        { int.MinValue, [0xFF, 0xFF, 0xFF, 0xFF, 0x0F] },
    };

    [Theory]
    [MemberData(nameof(IntEncodings))]
    public void Ints_encode_and_decode_like_Kafka(int value, byte[] expected)
    {
        var buffer = new byte[Varint.MaxIntBytes];
        var written = Varint.WriteInt(buffer, value);

        Assert.Equal(expected, buffer[..written]);
        Assert.Equal(expected.Length, Varint.SizeOfInt(value));
        Assert.True(Varint.TryReadInt(expected, out var read, out var bytesRead));
        Assert.Equal((value, expected.Length), (read, bytesRead));
    }

    [Theory]
    [InlineData(0L)]
    [InlineData(-1L)]
    [InlineData(1_700_000_000_000L)]
    [InlineData(-1_700_000_000_000L)]
    [InlineData(long.MaxValue)]
    [InlineData(long.MinValue)]
    public void Longs_round_trip(long value)
    {
        var buffer = new byte[Varint.MaxLongBytes];
        var written = Varint.WriteLong(buffer, value);

        Assert.Equal(Varint.SizeOfLong(value), written);
        Assert.True(Varint.TryReadLong(buffer, out var read, out var bytesRead));
        Assert.Equal((value, written), (read, bytesRead));
    }

    [Fact]
    public void Truncated_or_overlong_input_is_rejected()
    {
        Assert.False(Varint.TryReadInt([0x80], out _, out _));
        Assert.False(Varint.TryReadInt([0x80, 0x80, 0x80, 0x80, 0x80, 0x01], out _, out _));
        Assert.False(Varint.TryReadInt([0xFF, 0xFF, 0xFF, 0xFF, 0x7F], out _, out _)); // 35 bits
        Assert.False(Varint.TryReadLong([], out _, out _));
    }
}
