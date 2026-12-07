using Crossdock.Messaging.Groups;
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
        Assert.Equal(21 + (2 * 16) + 4 + 4, valueBytes.Length); // version 2: no retries, no parks
        Assert.Equal([2, 0, 0, 0, 0, 0, 0, 0, 10], valueBytes[..9]);
        Assert.Equal([0, 0, 0, 2], valueBytes[17..21]);
        Assert.Equal(key, OffsetRecord.DecodeKey(keyBytes));
        var decoded = OffsetRecord.DecodeValue(valueBytes);
        Assert.Equal((snapshot.Committed, snapshot.CommittedAtMs), (decoded.Committed, decoded.CommittedAtMs));
        Assert.Equal(snapshot.Acked, decoded.Acked);
        Assert.Equal(2, OffsetRecord.DecodeKey(OffsetRecord.EncodeKey(key with { Type = OffsetRecord.RedriveStateType })).Type);
    }

    [Fact]
    public void A_version_1_value_written_by_MSG_4_is_still_read()
    {
        byte[] v1 =
        [
            1, 0, 0, 0, 0, 0, 0, 0, 10, // version 1, committed 10
            0, 0, 1, 0x9a, 0xf0, 0x83, 0x9c, 0x00, // commit time
            0, 0, 0, 1, // one range
            0, 0, 0, 0, 0, 0, 0, 12, 0, 0, 0, 0, 0, 0, 0, 14,
        ];

        var decoded = OffsetRecord.DecodeValue(v1);

        Assert.Equal(10, decoded.Committed);
        Assert.Equal([new OffsetRange(12, 14)], decoded.Acked);
        Assert.Empty(decoded.Retries);
        Assert.Empty(decoded.Parks);
    }

    [Fact]
    public void Retries_and_own_and_inherited_parks_round_trip_in_version_2()
    {
        var id = Guid.Parse("01938c2e-0000-7000-8000-00000000abcd");
        var origin = Guid.Parse("01938c2e-0000-7000-8000-00000000eeee");
        var snapshot = new OffsetSnapshot(3, 99, [new OffsetRange(5, 6)])
        {
            Retries = [new RetryEntry(4, 2)],
            Parks =
            [
                new ParkEntry("a"u8.ToArray(), null, 3, ParkState.DeadLettered, id, 7, new StoredCause(FailureKind.Nack, 5, 1234, "cannot parse é")),
                new ParkEntry(null, null, 8, ParkState.Pending, id, 9, new StoredCause(FailureKind.VisibilityTimeout, 5, 1235, null)),
                ParkEntry.Inherited("b"u8.ToArray(), origin),
            ],
        };

        var decoded = OffsetRecord.DecodeValue(OffsetRecord.EncodeValue(snapshot));

        Assert.Equal(snapshot.Retries, decoded.Retries);
        Assert.Equal(3, decoded.Parks.Count);
        var own = decoded.Parks[0];
        Assert.Equal(("a", (Guid?)null, 3L, ParkState.DeadLettered, id, 7L), (System.Text.Encoding.UTF8.GetString(own.Key!), own.Origin, own.ParkedOffset, own.State, own.DeadLetterId, own.DlqPosition));
        Assert.Equal(snapshot.Parks[0].Cause, own.Cause);
        Assert.Null(decoded.Parks[1].Key);
        Assert.Equal(snapshot.Parks[1].Cause, decoded.Parks[1].Cause);
        Assert.Equal(origin, decoded.Parks[2].Origin);
        Assert.True(decoded.HasPendingDeadLetters);
    }

    [Fact]
    public void A_dead_letter_queue_state_round_trips_as_record_type_2()
    {
        var action = Guid.Parse("01938c2e-0000-7000-8000-000000000a01");
        var snapshot = new OffsetSnapshot(2, 99, [new OffsetRange(4, 5)])
        {
            Eligible = [new EligibleRange(2, 4, action), new EligibleRange(6, 9, action)],
            Retries = [new RetryEntry(6, 1)],
            Reletters = [new ReletterEntry(3, Guid.Parse("01938c2e-0000-7000-8000-000000000b02"), 9, new StoredCause(FailureKind.Nack, 5, 77, "again"), action)],
        };

        var bytes = OffsetRecord.EncodeValue(snapshot, OffsetRecord.RedriveStateType);
        var decoded = OffsetRecord.DecodeValue(bytes, OffsetRecord.RedriveStateType);

        Assert.Equal(1, bytes[0]);
        Assert.Equal(snapshot.Eligible, decoded.Eligible);
        Assert.Equal(snapshot.Retries, decoded.Retries);
        Assert.Equal(snapshot.Reletters, decoded.Reletters);
        Assert.True(decoded.HasPendingDeadLetters);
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
