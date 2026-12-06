using System.Buffers.Binary;
using Crossdock.Messaging.Storage;
using static Crossdock.Messaging.Tests.TestRecords;

namespace Crossdock.Messaging.Tests;

/// <summary>The record batch is Kafka's RecordBatch v2, field for field.</summary>
public class RecordBatchTests
{
    private static readonly LogRecord[] Sample =
    [
        new(100, 1_700_000_000_500, Bytes("a"), Bytes("one"), []),
        new(101, 1_700_000_000_000, null, Bytes("no key"), [new RecordHeader("trace", Bytes("t-1")), new RecordHeader("empty", null)]),
        new(102, 1_700_000_000_900, Bytes("a"), null, []),
    ];

    [Fact]
    public void The_header_fields_are_at_Kafka_v2_offsets()
    {
        var bytes = Encode(Sample);

        Assert.Equal(100, BinaryPrimitives.ReadInt64BigEndian(bytes));
        Assert.Equal(bytes.Length - 12, BinaryPrimitives.ReadInt32BigEndian(bytes.AsSpan(8)));
        Assert.Equal(-1, BinaryPrimitives.ReadInt32BigEndian(bytes.AsSpan(12))); // partition leader epoch
        Assert.Equal(2, bytes[16]); // magic
        Assert.Equal(Crc32C.Compute(bytes.AsSpan(21)), BinaryPrimitives.ReadUInt32BigEndian(bytes.AsSpan(17)));
        Assert.Equal(0, BinaryPrimitives.ReadInt16BigEndian(bytes.AsSpan(21))); // attributes
        Assert.Equal(2, BinaryPrimitives.ReadInt32BigEndian(bytes.AsSpan(23))); // last offset delta
        Assert.Equal(1_700_000_000_500, BinaryPrimitives.ReadInt64BigEndian(bytes.AsSpan(27))); // base (first) timestamp
        Assert.Equal(1_700_000_000_900, BinaryPrimitives.ReadInt64BigEndian(bytes.AsSpan(35))); // max timestamp
        Assert.Equal(-1, BinaryPrimitives.ReadInt64BigEndian(bytes.AsSpan(43))); // producer id
        Assert.Equal(-1, BinaryPrimitives.ReadInt16BigEndian(bytes.AsSpan(51))); // producer epoch
        Assert.Equal(-1, BinaryPrimitives.ReadInt32BigEndian(bytes.AsSpan(53))); // base sequence
        Assert.Equal(3, BinaryPrimitives.ReadInt32BigEndian(bytes.AsSpan(57))); // record count
    }

    [Fact]
    public void A_record_is_encoded_as_Kafka_encodes_it()
    {
        var bytes = Encode([new LogRecord(0, 1000, Bytes("k"), Bytes("v"), [])]);

        // length 8 (zigzag 0x10), attributes 0, timestampDelta 0, offsetDelta 0, keyLength 1 (0x02) 'k',
        // valueLength 1 (0x02) 'v', headerCount 0
        Assert.Equal(new byte[] { 0x10, 0x00, 0x00, 0x00, 0x02, (byte)'k', 0x02, (byte)'v', 0x00 }, bytes[61..]);
    }

    [Fact]
    public void Records_round_trip_with_null_keys_tombstones_headers_and_negative_timestamp_deltas()
    {
        var bytes = Encode(Sample);
        Assert.Equal(BatchCheck.Valid, RecordBatch.Check(bytes, out var header));

        var records = new List<LogRecord>();
        RecordBatch.ReadRecords(bytes, header, long.MinValue, records);

        Assert.Equal(3, records.Count);
        for (var i = 0; i < 3; i++)
        {
            Assert.Equal(Sample[i].Offset, records[i].Offset);
            Assert.Equal(Sample[i].Timestamp, records[i].Timestamp);
            Assert.Equal(Sample[i].Key, records[i].Key);
            Assert.Equal(Sample[i].Value, records[i].Value);
            Assert.Equal(Sample[i].Headers.Select(h => (h.Key, Text(h.Value))), records[i].Headers.Select(h => (h.Key, Text(h.Value))));
        }

        Assert.True(records[2].IsTombstone);
        Assert.Null(records[1].Key);
    }

    [Fact]
    public void Reading_from_an_offset_inside_a_batch_skips_the_earlier_records()
    {
        var bytes = Encode(Sample);
        RecordBatch.Check(bytes, out var header);
        var records = new List<LogRecord>();

        RecordBatch.ReadRecords(bytes, header, 101, records);

        Assert.Equal([101L, 102L], records.Select(r => r.Offset));
    }

    [Fact]
    public void Check_reports_zero_bad_crc_bad_magic_and_bad_length()
    {
        var bytes = Encode(Sample);

        Assert.Equal(BatchCheck.Zero, RecordBatch.Check(new byte[200], out _));

        var flipped = (byte[])bytes.Clone();
        flipped[^1] ^= 0x01;
        Assert.Equal(BatchCheck.BadCrc, RecordBatch.Check(flipped, out _));

        var magic = (byte[])bytes.Clone();
        magic[16] = 1;
        Assert.Equal(BatchCheck.BadMagic, RecordBatch.Check(magic, out _));

        Assert.Equal(BatchCheck.BadLength, RecordBatch.Check(bytes.AsSpan(0, bytes.Length - 1), out _));

        var length = (byte[])bytes.Clone();
        BinaryPrimitives.WriteInt32BigEndian(length.AsSpan(8), 3);
        Assert.Equal(BatchCheck.BadLength, RecordBatch.Check(length, out _));
    }

    private static byte[] Encode(IReadOnlyList<LogRecord> records)
    {
        var bytes = new byte[RecordBatch.SizeOf(records)];
        RecordBatch.Write(bytes, records);
        return bytes;
    }
}
