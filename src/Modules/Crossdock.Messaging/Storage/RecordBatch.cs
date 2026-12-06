using System.Buffers.Binary;
using System.Text;

namespace Crossdock.Messaging.Storage;

/// <summary>The fixed 61-byte header of a record batch.</summary>
internal readonly record struct BatchHeader(
    long BaseOffset,
    int BatchLength,
    int PartitionLeaderEpoch,
    byte Magic,
    uint Crc,
    short Attributes,
    int LastOffsetDelta,
    long BaseTimestamp,
    long MaxTimestamp,
    long ProducerId,
    short ProducerEpoch,
    int BaseSequence,
    int RecordCount)
{
    /// <summary>The whole batch on disk: the 12-byte log overhead (base offset and length) plus <see cref="BatchLength"/>.</summary>
    public int TotalSize => BatchLength + RecordBatch.LogOverhead;

    public long LastOffset => BaseOffset + LastOffsetDelta;

    public long NextOffset => LastOffset + 1;
}

/// <summary>Why a stored batch is not valid. Crash recovery stops at the first one.</summary>
internal enum BatchCheck
{
    Valid,

    /// <summary>The bytes are all zero: the unwritten, preallocated tail of a segment.</summary>
    Zero,

    /// <summary>Fewer bytes are left than a batch needs.</summary>
    Truncated,

    /// <summary>The length field is impossible (too small, or past the end of the segment).</summary>
    BadLength,

    /// <summary>The magic byte is not 2.</summary>
    BadMagic,

    /// <summary>The CRC32C does not match.</summary>
    BadCrc,
}

/// <summary>
/// The on-disk and (later) wire format of a record batch: Kafka's RecordBatch v2, byte for byte, big-endian.
/// <code>
/// offset size field
///      0    8 baseOffset            first offset in the batch
///      8    4 batchLength           bytes after this field (total size - 12)
///     12    4 partitionLeaderEpoch  -1 (no replication yet)
///     16    1 magic                 2
///     17    4 crc                   CRC32C of bytes 21..end (attributes to the last record)
///     21    2 attributes            0: no compression, create time, not transactional, not control;
///                                   bit 15 set (Crossdock): a pointer batch
///     23    4 lastOffsetDelta       last offset - baseOffset
///     27    8 baseTimestamp         first record's timestamp (Unix ms)
///     35    8 maxTimestamp          largest record timestamp
///     43    8 producerId            -1 (no idempotent producers yet)
///     51    2 producerEpoch         -1
///     53    4 baseSequence          -1
///     57    4 recordCount
///     61    … records
/// record: length varint, attributes int8 (0; Crossdock: bit 0 manifest, bit 1 routing key), timestampDelta varlong, offsetDelta varint,
///         keyLength varint (-1 = null), key, valueLength varint (-1 = null: a tombstone), value,
///         headerCount varint, then per header: keyLength varint, UTF-8 key, valueLength varint (-1 = null), value.
/// </code>
/// </summary>
internal static class RecordBatch
{
    public const int BaseOffsetOffset = 0;
    public const int BatchLengthOffset = 8;
    public const int PartitionLeaderEpochOffset = 12;
    public const int MagicOffset = 16;
    public const int CrcOffset = 17;
    public const int AttributesOffset = 21;
    public const int LastOffsetDeltaOffset = 23;
    public const int BaseTimestampOffset = 27;
    public const int MaxTimestampOffset = 35;
    public const int ProducerIdOffset = 43;
    public const int ProducerEpochOffset = 51;
    public const int BaseSequenceOffset = 53;
    public const int RecordCountOffset = 57;
    public const int HeaderSize = 61;

    /// <summary>Base offset and batch length, which come before the length they describe.</summary>
    public const int LogOverhead = 12;

    public const byte Magic = 2;
    public const int NoPartitionLeaderEpoch = -1;
    public const long NoProducerId = -1;
    public const short NoProducerEpoch = -1;
    public const int NoSequence = -1;

    /// <summary>
    /// Batch attribute bit 15, which Kafka leaves unused: every record of the batch is a pointer into an exchange log (see
    /// <c>Exchanges.PointerRecord</c>). Readers of a queue resolve such records to the messages they point at.
    /// </summary>
    public const short PointerBatch = unchecked((short)0x8000);

    /// <summary>The smallest possible batch: the header and one record with no key, value or headers.</summary>
    public const int MinBatchSize = HeaderSize + 7;

    /// <summary>The encoded size of a batch holding <paramref name="records"/> (offsets ascending, the first is the base).</summary>
    public static int SizeOf(IReadOnlyList<LogRecord> records)
    {
        var size = (long)HeaderSize;
        var baseOffset = records[0].Offset;
        var baseTimestamp = records[0].Timestamp;
        foreach (var record in records)
        {
            var body = BodySize(record, baseOffset, baseTimestamp);
            size += Varint.SizeOfInt(body) + body;
        }

        return size > int.MaxValue ? int.MaxValue : (int)size;
    }

    /// <summary>
    /// Encodes the batch into <paramref name="destination"/> (at least <see cref="SizeOf"/> bytes) and fills in its CRC.
    /// <paramref name="attributes"/> are the batch attributes: 0, or <see cref="PointerBatch"/>. Returns the batch header.
    /// </summary>
    public static BatchHeader Write(Span<byte> destination, IReadOnlyList<LogRecord> records, short attributes = 0)
    {
        if (records.Count == 0)
            throw new ArgumentException("A batch needs at least one record.", nameof(records));

        var baseOffset = records[0].Offset;
        var baseTimestamp = records[0].Timestamp;
        var maxTimestamp = long.MinValue;
        var position = HeaderSize;
        foreach (var record in records)
        {
            maxTimestamp = Math.Max(maxTimestamp, record.Timestamp);
            position += WriteRecord(destination[position..], record, baseOffset, baseTimestamp);
        }

        var header = new BatchHeader(
            BaseOffset: baseOffset,
            BatchLength: position - LogOverhead,
            PartitionLeaderEpoch: NoPartitionLeaderEpoch,
            Magic: Magic,
            Crc: 0,
            Attributes: attributes,
            LastOffsetDelta: checked((int)(records[^1].Offset - baseOffset)),
            BaseTimestamp: baseTimestamp,
            MaxTimestamp: maxTimestamp,
            ProducerId: NoProducerId,
            ProducerEpoch: NoProducerEpoch,
            BaseSequence: NoSequence,
            RecordCount: records.Count);

        WriteHeader(destination, header);
        var crc = Crc32C.Compute(destination[AttributesOffset..position]);
        BinaryPrimitives.WriteUInt32BigEndian(destination[CrcOffset..], crc);
        return header with { Crc = crc };
    }

    /// <summary>Reads the base offset and batch length, the first 12 bytes.</summary>
    public static (long BaseOffset, int BatchLength) ReadPrefix(ReadOnlySpan<byte> source) =>
        (BinaryPrimitives.ReadInt64BigEndian(source), BinaryPrimitives.ReadInt32BigEndian(source[BatchLengthOffset..]));

    /// <summary>Reads the 61-byte header. <paramref name="source"/> must hold at least <see cref="HeaderSize"/> bytes.</summary>
    public static BatchHeader ReadHeader(ReadOnlySpan<byte> source) => new(
        BaseOffset: BinaryPrimitives.ReadInt64BigEndian(source),
        BatchLength: BinaryPrimitives.ReadInt32BigEndian(source[BatchLengthOffset..]),
        PartitionLeaderEpoch: BinaryPrimitives.ReadInt32BigEndian(source[PartitionLeaderEpochOffset..]),
        Magic: source[MagicOffset],
        Crc: BinaryPrimitives.ReadUInt32BigEndian(source[CrcOffset..]),
        Attributes: BinaryPrimitives.ReadInt16BigEndian(source[AttributesOffset..]),
        LastOffsetDelta: BinaryPrimitives.ReadInt32BigEndian(source[LastOffsetDeltaOffset..]),
        BaseTimestamp: BinaryPrimitives.ReadInt64BigEndian(source[BaseTimestampOffset..]),
        MaxTimestamp: BinaryPrimitives.ReadInt64BigEndian(source[MaxTimestampOffset..]),
        ProducerId: BinaryPrimitives.ReadInt64BigEndian(source[ProducerIdOffset..]),
        ProducerEpoch: BinaryPrimitives.ReadInt16BigEndian(source[ProducerEpochOffset..]),
        BaseSequence: BinaryPrimitives.ReadInt32BigEndian(source[BaseSequenceOffset..]),
        RecordCount: BinaryPrimitives.ReadInt32BigEndian(source[RecordCountOffset..]));

    /// <summary>
    /// Checks the batch that starts at the beginning of <paramref name="source"/> (which runs to the end of the readable
    /// region): length, magic and CRC32C. On <see cref="BatchCheck.Valid"/>, <paramref name="header"/> is its header.
    /// </summary>
    public static BatchCheck Check(ReadOnlySpan<byte> source, out BatchHeader header)
    {
        header = default;
        if (source.Length < LogOverhead)
            return source.ContainsAnyExcept((byte)0) ? BatchCheck.Truncated : BatchCheck.Zero;

        var (_, batchLength) = ReadPrefix(source);
        if (batchLength == 0 && !source[..LogOverhead].ContainsAnyExcept((byte)0))
            return BatchCheck.Zero;
        if (batchLength < HeaderSize - LogOverhead)
            return BatchCheck.BadLength;
        if ((long)batchLength + LogOverhead > source.Length)
            return source.Length < HeaderSize ? BatchCheck.Truncated : BatchCheck.BadLength;

        header = ReadHeader(source);
        if (header.Magic != Magic)
            return BatchCheck.BadMagic;
        if (header.RecordCount < 1 || header.LastOffsetDelta < 0)
            return BatchCheck.BadLength;

        var crc = Crc32C.Compute(source[AttributesOffset..header.TotalSize]);
        return crc == header.Crc ? BatchCheck.Valid : BatchCheck.BadCrc;
    }

    /// <summary>
    /// Decodes the records of a checked batch, adding those at or after <paramref name="minOffset"/> to <paramref name="output"/>.
    /// Throws <see cref="LogCorruptionException"/> if the records do not parse.
    /// </summary>
    public static void ReadRecords(ReadOnlySpan<byte> batch, in BatchHeader header, long minOffset, List<LogRecord> output)
    {
        var position = HeaderSize;
        var end = header.TotalSize;
        for (var i = 0; i < header.RecordCount; i++)
        {
            var span = batch[position..end];
            if (!Varint.TryReadInt(span, out var length, out var read) || length < 1 || read + length > span.Length)
                throw Corrupt(header, "record length");

            var record = span.Slice(read, length);
            position += read + length;
            var attributes = record[0];
            var p = 1;
            var timestampDelta = ReadLong(record, ref p, header);
            var offsetDelta = ReadInt(record, ref p, header);
            var offset = header.BaseOffset + offsetDelta;
            if (offset < minOffset)
                continue;

            var key = ReadBytes(record, ref p, header);
            var value = ReadBytes(record, ref p, header);
            var headerCount = ReadInt(record, ref p, header);
            if (headerCount < 0)
                throw Corrupt(header, "header count");

            IReadOnlyList<RecordHeader> headers = [];
            if (headerCount > 0)
            {
                var list = new List<RecordHeader>(headerCount);
                for (var h = 0; h < headerCount; h++)
                {
                    var headerKey = ReadBytes(record, ref p, header) ?? throw Corrupt(header, "null header key");
                    list.Add(new RecordHeader(Encoding.UTF8.GetString(headerKey), ReadBytes(record, ref p, header)));
                }

                headers = list;
            }

            output.Add(new LogRecord(offset, header.BaseTimestamp + timestampDelta, key, value, headers, attributes, header.Attributes));
        }
    }

    private static void WriteHeader(Span<byte> destination, in BatchHeader header)
    {
        BinaryPrimitives.WriteInt64BigEndian(destination, header.BaseOffset);
        BinaryPrimitives.WriteInt32BigEndian(destination[BatchLengthOffset..], header.BatchLength);
        BinaryPrimitives.WriteInt32BigEndian(destination[PartitionLeaderEpochOffset..], header.PartitionLeaderEpoch);
        destination[MagicOffset] = header.Magic;
        BinaryPrimitives.WriteUInt32BigEndian(destination[CrcOffset..], header.Crc);
        BinaryPrimitives.WriteInt16BigEndian(destination[AttributesOffset..], header.Attributes);
        BinaryPrimitives.WriteInt32BigEndian(destination[LastOffsetDeltaOffset..], header.LastOffsetDelta);
        BinaryPrimitives.WriteInt64BigEndian(destination[BaseTimestampOffset..], header.BaseTimestamp);
        BinaryPrimitives.WriteInt64BigEndian(destination[MaxTimestampOffset..], header.MaxTimestamp);
        BinaryPrimitives.WriteInt64BigEndian(destination[ProducerIdOffset..], header.ProducerId);
        BinaryPrimitives.WriteInt16BigEndian(destination[ProducerEpochOffset..], header.ProducerEpoch);
        BinaryPrimitives.WriteInt32BigEndian(destination[BaseSequenceOffset..], header.BaseSequence);
        BinaryPrimitives.WriteInt32BigEndian(destination[RecordCountOffset..], header.RecordCount);
    }

    private static int BodySize(LogRecord record, long baseOffset, long baseTimestamp)
    {
        var size = 1
            + Varint.SizeOfLong(record.Timestamp - baseTimestamp)
            + Varint.SizeOfInt(checked((int)(record.Offset - baseOffset)))
            + BytesSize(record.Key)
            + BytesSize(record.Value)
            + Varint.SizeOfInt(record.Headers.Count);
        foreach (var h in record.Headers)
            size += BytesSize(Encoding.UTF8.GetByteCount(h.Key)) + BytesSize(h.Value);
        return size;
    }

    private static int BytesSize(byte[]? bytes) => bytes is null ? Varint.SizeOfInt(-1) : BytesSize(bytes.Length);

    private static int BytesSize(int length) => Varint.SizeOfInt(length) + length;

    private static int WriteRecord(Span<byte> destination, LogRecord record, long baseOffset, long baseTimestamp)
    {
        var body = BodySize(record, baseOffset, baseTimestamp);
        var p = Varint.WriteInt(destination, body);
        destination[p++] = record.Attributes;
        p += Varint.WriteLong(destination[p..], record.Timestamp - baseTimestamp);
        p += Varint.WriteInt(destination[p..], (int)(record.Offset - baseOffset));
        p += WriteBytes(destination[p..], record.Key);
        p += WriteBytes(destination[p..], record.Value);
        p += Varint.WriteInt(destination[p..], record.Headers.Count);
        foreach (var h in record.Headers)
        {
            var keyLength = Encoding.UTF8.GetByteCount(h.Key);
            p += Varint.WriteInt(destination[p..], keyLength);
            p += Encoding.UTF8.GetBytes(h.Key, destination[p..]);
            p += WriteBytes(destination[p..], h.Value);
        }

        return p;
    }

    private static int WriteBytes(Span<byte> destination, byte[]? bytes)
    {
        if (bytes is null)
            return Varint.WriteInt(destination, -1);
        var p = Varint.WriteInt(destination, bytes.Length);
        bytes.CopyTo(destination[p..]);
        return p + bytes.Length;
    }

    private static long ReadLong(ReadOnlySpan<byte> record, ref int p, in BatchHeader header)
    {
        if (p > record.Length || !Varint.TryReadLong(record[p..], out var value, out var read))
            throw Corrupt(header, "varlong");
        p += read;
        return value;
    }

    private static int ReadInt(ReadOnlySpan<byte> record, ref int p, in BatchHeader header)
    {
        if (p > record.Length || !Varint.TryReadInt(record[p..], out var value, out var read))
            throw Corrupt(header, "varint");
        p += read;
        return value;
    }

    private static byte[]? ReadBytes(ReadOnlySpan<byte> record, ref int p, in BatchHeader header)
    {
        var length = ReadInt(record, ref p, header);
        if (length == -1)
            return null;
        if (length < -1 || p + length > record.Length)
            throw Corrupt(header, "field length");
        var bytes = record.Slice(p, length).ToArray();
        p += length;
        return bytes;
    }

    private static LogCorruptionException Corrupt(in BatchHeader header, string what) =>
        new($"The batch at base offset {header.BaseOffset} has a bad {what}.");
}
