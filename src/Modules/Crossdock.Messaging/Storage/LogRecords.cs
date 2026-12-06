namespace Crossdock.Messaging.Storage;

/// <summary>A record header: a UTF-8 key and an optional value, as in Kafka.</summary>
internal sealed record RecordHeader(string Key, byte[]? Value);

/// <summary>
/// A record to append. A null <see cref="Value"/> is a tombstone: compaction removes the key after the tombstone retention.
/// Without a <see cref="Timestamp"/> (Unix milliseconds) the log stamps the record with its clock.
/// </summary>
internal sealed record AppendRecord(byte[]? Key, byte[]? Value, long? Timestamp = null, IReadOnlyList<RecordHeader>? Headers = null);

/// <summary>A record as stored: its offset, timestamp (Unix milliseconds), key, value and headers.</summary>
internal sealed record LogRecord(long Offset, long Timestamp, byte[]? Key, byte[]? Value, IReadOnlyList<RecordHeader> Headers)
{
    public bool IsTombstone => Value is null;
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
