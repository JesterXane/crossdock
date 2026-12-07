namespace Crossdock.Messaging.Storage;

/// <summary>A record header: a UTF-8 key and an optional value, as in Kafka.</summary>
internal sealed record RecordHeader(string Key, byte[]? Value);

/// <summary>
/// A record to append. A null <see cref="Value"/> is a tombstone: compaction removes the key after the tombstone retention.
/// Without a <see cref="Timestamp"/> (Unix milliseconds) the log stamps the record with its clock. <see cref="Attributes"/> is
/// the record's attributes byte, which Kafka leaves unused (0); Crossdock flags its reserved exchange-log records with it
/// (see <see cref="RecordAttributes"/>).
/// </summary>
internal sealed record AppendRecord(
    byte[]? Key, byte[]? Value, long? Timestamp = null, IReadOnlyList<RecordHeader>? Headers = null, byte Attributes = RecordAttributes.None);

/// <summary>
/// A record as stored: its offset, timestamp (Unix milliseconds), key, value and headers, its own attributes byte, and the
/// attributes of the batch it was stored in (see <see cref="RecordBatch.PointerBatch"/>).
/// </summary>
internal sealed record LogRecord(
    long Offset, long Timestamp, byte[]? Key, byte[]? Value, IReadOnlyList<RecordHeader> Headers,
    byte Attributes = RecordAttributes.None, short BatchAttributes = 0)
{
    public bool IsTombstone => Value is null;

    /// <summary>True for a pointer record: a record of a pointer batch (batch attribute bit 15).</summary>
    public bool IsPointer => (BatchAttributes & RecordBatch.PointerBatch) != 0;

    /// <summary>True for a reserved record of an exchange log (a manifest or a routing key), which readers skip.</summary>
    public bool IsReserved => (Attributes & RecordAttributes.Reserved) != 0;
}

/// <summary>
/// The bits of a record's attributes byte. Kafka defines none (the byte is always 0); Crossdock uses two, only in exchange
/// logs, to mark the reserved records a store-once delivery writes next to the message in the same batch.
/// </summary>
internal static class RecordAttributes
{
    public const byte None = 0;

    /// <summary>Bit 0: the delivery manifest, listing the queues the message was routed to.</summary>
    public const byte Manifest = 1;

    /// <summary>Bit 1: the routing key the message was published with.</summary>
    public const byte RoutingKey = 2;

    /// <summary>Both reserved bits: a record with either is not a message.</summary>
    public const byte Reserved = Manifest | RoutingKey;
}

/// <summary>The offsets given to an appended batch, and where it went.</summary>
internal sealed record AppendResult(long BaseOffset, long LastOffset, int BatchBytes, long LogEndOffset);

internal enum AppendErrorCode
{
    /// <summary>The batch has no records.</summary>
    Empty,

    /// <summary>The encoded batch is larger than a whole segment.</summary>
    BatchTooLarge,

    /// <summary>The log is compacted, and compaction needs a key on every record.</summary>
    KeyRequired,

    /// <summary>The log was sealed (its partition was split or merged): it takes no more appends.</summary>
    Sealed,
}

/// <summary>An expected failure of an append.</summary>
internal sealed record AppendError(AppendErrorCode Code, string Message);

/// <summary>How much work a read did: used to prove that a read seeks through the offset index instead of scanning.</summary>
internal sealed record ReadDiagnostics(int SegmentsVisited, int IndexLookups, long BytesScanned, int StartPosition);

/// <summary>
/// How much work a timestamp lookup did: used to prove that it finds the offset through the time index instead of scanning.
/// Segments whose largest timestamp is below the target are skipped from their in-memory metadata without touching a file;
/// in the segment searched, the time index is binary-searched (one lookup), then the offset index (one lookup), then the
/// batches from that entry are scanned until one has a record at or after the target.
/// </summary>
internal sealed record TimeLookupDiagnostics(
    int SegmentsSkipped, int SegmentsSearched, int TimeIndexLookups, int OffsetIndexLookups, int BatchesScanned, long BytesScanned);

/// <summary>
/// Records from a read, in offset order. <see cref="NextOffset"/> is the offset to read next; <see cref="LogEndOffset"/> is
/// the offset the next append will get.
/// </summary>
internal sealed record LogReadResult(IReadOnlyList<LogRecord> Records, long NextOffset, long LogEndOffset, ReadDiagnostics Diagnostics);

internal enum ReadErrorCode
{
    /// <summary>The offset is below the log start (deleted by retention) or above the log end.</summary>
    OffsetOutOfRange,
}

/// <summary>An expected failure of a read.</summary>
internal sealed record ReadError(ReadErrorCode Code, string Message, long LogStartOffset, long LogEndOffset);

/// <summary>Stored bytes failed their checksum or structure check outside crash recovery. Never skipped silently.</summary>
internal sealed class LogCorruptionException(string message) : Exception(message);
