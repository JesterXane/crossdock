using Crossdock.Messaging.Groups.Offsets;
using Crossdock.Messaging.Storage;

namespace Crossdock.Messaging.Tests.Groups;

public class OffsetRecordTests
{
    [Fact]
    public void Key_and_value_round_trip_in_the_documented_layout()
    {
        var key = new OffsetKey(Guid.Parse("01938c2e-0000-7000-8000-000000000001"), Guid.Parse("01938c2e-0000-7000-8000-0000000000ff"));
        var snapshot = new OffsetSnapshot(10, 1_765_000_000_000, [new OffsetRange(12, 14), new OffsetRange(20, 21)]);

        var keyBytes = OffsetRecord.EncodeKey(key);
        var valueBytes = OffsetRecord.EncodeValue(snapshot);

        Assert.Equal(34, keyBytes.Length);
        Assert.Equal([1, 1, 0x01, 0x93, 0x8c, 0x2e], keyBytes[..6]);
        Assert.Equal(0xff, keyBytes[33]);
        Assert.Equal(21 + (2 * 16), valueBytes.Length);
        Assert.Equal([1, 0, 0, 0, 0, 0, 0, 0, 10], valueBytes[..9]);
        Assert.Equal([0, 0, 0, 2], valueBytes[17..21]);
        Assert.Equal(key, OffsetRecord.DecodeKey(keyBytes));
        var decoded = OffsetRecord.DecodeValue(valueBytes);
        Assert.Equal((snapshot.Committed, snapshot.CommittedAtMs), (decoded.Committed, decoded.CommittedAtMs));
        Assert.Equal(snapshot.Acked, decoded.Acked);
    }

    [Fact]
    public void Ranges_that_overlap_touch_the_committed_offset_or_are_unsorted_are_corruption()
    {
        Assert.Throws<LogCorruptionException>(() => OffsetRecord.DecodeValue(OffsetRecord.EncodeValue(new OffsetSnapshot(10, 0, [new OffsetRange(10, 12)]))));
        Assert.Throws<LogCorruptionException>(() => OffsetRecord.DecodeValue(OffsetRecord.EncodeValue(new OffsetSnapshot(0, 0, [new OffsetRange(5, 8), new OffsetRange(7, 9)]))));
        Assert.Throws<LogCorruptionException>(() => OffsetRecord.DecodeValue(OffsetRecord.EncodeValue(new OffsetSnapshot(0, 0, [new OffsetRange(5, 8), new OffsetRange(1, 2)]))));
        Assert.Throws<LogCorruptionException>(() => OffsetRecord.DecodeKey(new byte[33]));
        Assert.Throws<LogCorruptionException>(() => OffsetRecord.DecodeValue(new byte[] { 2, 0 }));
    }

    [Fact]
    public void The_committed_offset_advances_to_the_lowest_unacked_offset()
    {
        var acks = new AckState(0);
        acks.Ack(2);
        acks.Ack(4);
        acks.Ack(3);
        Assert.Equal(0, acks.Committed);
        Assert.Equal([new OffsetRange(2, 5)], acks.Ranges);
        Assert.Equal(3, acks.AckedAbove);

        acks.Ack(1);
        Assert.Equal(0, acks.Committed);
        acks.Ack(0);
        Assert.Equal(5, acks.Committed);
        Assert.Empty(acks.Ranges);

        acks.Ack(9);
        acks.Ack(7);
        Assert.True(acks.IsAcked(7) && acks.IsAcked(9) && acks.IsAcked(4));
        Assert.False(acks.IsAcked(5) || acks.IsAcked(8) || acks.IsAcked(10));
        acks.AdvanceTo(8);
        Assert.Equal(8, acks.Committed);
        Assert.Equal([new OffsetRange(9, 10)], acks.Ranges);
        acks.Ack(8);
        Assert.Equal(10, acks.Committed);
        Assert.Empty(acks.Ranges);
    }
}
