using System.Buffers.Binary;

namespace Crossdock.Messaging.Storage;

/// <summary>The two kinds of segment index: offset → file position, and timestamp → offset.</summary>
internal enum IndexKind
{
    Offset,
    Time,
}

/// <summary>What the header of an index file says about it.</summary>
internal enum IndexState
{
    /// <summary>Missing, unreadable, for another segment, or the checksum or length is wrong: rebuild it from the segment.</summary>
    Invalid,

    /// <summary>The index of an active segment that was not closed cleanly. Each entry must be checked before use.</summary>
    Unsealed,

    /// <summary>Sealed with a matching CRC32C: every entry can be trusted.</summary>
    Sealed,
}

/// <summary>
/// A segment index file: a 32-byte header followed by fixed-size entries, big-endian.
/// <code>
/// offset size field
///      0    4 magic          "CXOI" (offset index) or "CXTI" (time index)
///      4    1 version        1
///      5    1 flags          bit 0: sealed (count, segment length and CRC are final)
///      6    2 entrySize      8 (offset index) or 12 (time index)
///      8    8 baseOffset     the segment's base offset
///     16    4 entryCount
///     20    4 segmentLength  bytes of the segment the index covers (when sealed)
///     24    4 crc            CRC32C of bytes 0..23 and every entry (when sealed)
///     28    4 reserved       0
///     32    … entries
/// offset index entry: relativeOffset int32, position int32
/// time index entry:   timestamp int64, relativeOffset int32
/// </code>
/// An active index is preallocated to its capacity and mapped read-write; entries are written before the entry count is
/// advanced, so a reader never sees a half-written entry. When the segment rolls, the index is sealed, truncated to its
/// entries and mapped read-only.
/// </summary>
internal sealed class IndexFile : IDisposable
{
    public const int HeaderSize = 32;
    public const int OffsetEntrySize = 8;
    public const int TimeEntrySize = 12;

    private const int MagicOffset = 0;
    private const int VersionOffset = 4;
    private const int FlagsOffset = 5;
    private const int EntrySizeOffset = 6;
    private const int BaseOffsetOffset = 8;
    private const int CountOffset = 16;
    private const int SegmentLengthOffset = 20;
    private const int CrcOffset = 24;
    private const byte Version = 1;
    private const byte SealedFlag = 1;
    private const uint OffsetMagic = 0x43584F49; // "CXOI"
    private const uint TimeMagic = 0x43585449; // "CXTI"

    private MappedFile _file;
    private int _count;

    private IndexFile(MappedFile file, IndexKind kind, long baseOffset, int count)
    {
        _file = file;
        Kind = kind;
        BaseOffset = baseOffset;
        _count = count;
    }

    public IndexKind Kind { get; }

    public long BaseOffset { get; }

    public string Path => _file.Path;

    public int EntrySize => EntrySizeOf(Kind);

    /// <summary>Entries readers may use. Advanced only after the entry is written.</summary>
    public int Count => Volatile.Read(ref _count);

    public int Capacity => (_file.Length - HeaderSize) / EntrySize;

    public bool IsFull => Count >= Capacity;

    public bool Writable => _file.Writable;

    /// <summary>The file's length on disk while mapped.</summary>
    public int FileLength => _file.Length;

    public static int EntrySizeOf(IndexKind kind) => kind == IndexKind.Offset ? OffsetEntrySize : TimeEntrySize;

    /// <summary>
    /// Opens or creates the index of an active segment, read-write at room for <paramref name="capacity"/> entries.
    /// <paramref name="state"/> says whether the existing content can be trusted; when it is <see cref="IndexState.Invalid"/>
    /// the index starts empty and the caller rebuilds it.
    /// </summary>
    public static IndexFile OpenActive(string path, IndexKind kind, long baseOffset, int capacity, out IndexState state, out int sealedSegmentLength)
    {
        var existing = Inspect(path, kind, baseOffset, out var count, out sealedSegmentLength, requireExactLength: false);
        capacity = Math.Max(capacity, existing == IndexState.Invalid ? 0 : count);
        var file = MappedFile.Open(path, HeaderSize + capacity * EntrySizeOf(kind), writable: true);
        var index = new IndexFile(file, kind, baseOffset, existing == IndexState.Invalid ? 0 : count);
        state = existing;
        if (existing == IndexState.Invalid)
            index.ResetHeader();
        return index;
    }

    /// <summary>Opens the sealed index of a closed segment read-only. Null when it is not valid for a segment of that length.</summary>
    public static IndexFile? OpenSealed(string path, IndexKind kind, long baseOffset, int segmentLength)
    {
        var state = Inspect(path, kind, baseOffset, out var count, out var sealedLength, requireExactLength: true);
        if (state != IndexState.Sealed || sealedLength != segmentLength)
            return null;
        return new IndexFile(MappedFile.Open(path, HeaderSize + count * EntrySizeOf(kind), writable: false), kind, baseOffset, count);
    }

    /// <summary>Writes a complete, sealed index file in one go (for rebuilt and compacted segments).</summary>
    public static void WriteSealed(string path, IndexKind kind, long baseOffset, ReadOnlySpan<byte> entries, int segmentLength)
    {
        var entrySize = EntrySizeOf(kind);
        var bytes = new byte[HeaderSize + entries.Length];
        entries.CopyTo(bytes.AsSpan(HeaderSize));
        WriteHeader(bytes, kind, baseOffset, entries.Length / entrySize, segmentLength, isSealed: true);
        using var stream = new FileStream(path, FileMode.Create, FileAccess.Write, FileShare.Read | FileShare.Delete);
        stream.Write(bytes);
        stream.Flush(flushToDisk: true);
    }

    public static void EncodeOffsetEntry(Span<byte> destination, int relativeOffset, int position)
    {
        BinaryPrimitives.WriteInt32BigEndian(destination, relativeOffset);
        BinaryPrimitives.WriteInt32BigEndian(destination[4..], position);
    }

    public static void EncodeTimeEntry(Span<byte> destination, long timestamp, int relativeOffset)
    {
        BinaryPrimitives.WriteInt64BigEndian(destination, timestamp);
        BinaryPrimitives.WriteInt32BigEndian(destination[8..], relativeOffset);
    }

    /// <summary>Offset index entry <paramref name="i"/>: (absolute offset, position).</summary>
    public (long Offset, int Position) OffsetEntry(int i)
    {
        var entry = Entry(i);
        return (BaseOffset + BinaryPrimitives.ReadInt32BigEndian(entry), BinaryPrimitives.ReadInt32BigEndian(entry[4..]));
    }

    /// <summary>Time index entry <paramref name="i"/>: (timestamp, absolute offset).</summary>
    public (long Timestamp, long Offset) TimeEntry(int i)
    {
        var entry = Entry(i);
        return (BinaryPrimitives.ReadInt64BigEndian(entry), BaseOffset + BinaryPrimitives.ReadInt32BigEndian(entry[8..]));
    }

    public void AppendOffset(long offset, int position)
    {
        EncodeOffsetEntry(Entry(_count), checked((int)(offset - BaseOffset)), position);
        Publish(_count + 1);
    }

    public void AppendTime(long timestamp, long offset)
    {
        EncodeTimeEntry(Entry(_count), timestamp, checked((int)(offset - BaseOffset)));
        Publish(_count + 1);
    }

    /// <summary>Drops every entry from <paramref name="count"/> on (crash recovery).</summary>
    public void TruncateTo(int count)
    {
        if (count >= _count)
            return;
        _file.Span.Slice(HeaderSize + count * EntrySize, (_count - count) * EntrySize).Clear();
        Publish(count);
    }

    /// <summary>Marks an active index as being written again (clears the seal of a clean shutdown).</summary>
    public void Unseal()
    {
        WriteHeader(_file.Span, Kind, BaseOffset, _count, 0, isSealed: false);
    }

    /// <summary>Seals the index in place without truncating it: at a clean shutdown of the active segment.</summary>
    public void SealInPlace(int segmentLength)
    {
        WriteHeader(_file.Span, Kind, BaseOffset, _count, segmentLength, isSealed: true);
        _file.Flush();
    }

    /// <summary>
    /// Seals the index of a segment that is rolling: flush, unmap, truncate the file to its entries, write the sealed
    /// header, and map it again read-only. The caller holds the segment's gate, so no reader is using the old map.
    /// </summary>
    public void SealAndTruncate(int segmentLength)
    {
        var count = _count;
        var length = HeaderSize + count * EntrySize;
        var bytes = _file.Span[..length].ToArray();
        _file.Flush();
        _file.Dispose();

        WriteHeader(bytes, Kind, BaseOffset, count, segmentLength, isSealed: true);
        using (var stream = new FileStream(Path, FileMode.Open, FileAccess.ReadWrite, FileShare.ReadWrite | FileShare.Delete))
        {
            stream.SetLength(length);
            stream.Position = 0;
            stream.Write(bytes, 0, HeaderSize);
            stream.Flush(flushToDisk: true);
        }

        _file = MappedFile.Open(Path, length, writable: false);
    }

    public void Flush() => _file.Flush();

    public void Dispose() => _file.Dispose();

    private Span<byte> Entry(int i) => _file.Span.Slice(HeaderSize + i * EntrySize, EntrySize);

    private void Publish(int count)
    {
        Volatile.Write(ref _count, count);
        BinaryPrimitives.WriteInt32BigEndian(_file.Span[CountOffset..], count);
    }

    private void ResetHeader()
    {
        _file.Span[HeaderSize..].Clear();
        WriteHeader(_file.Span, Kind, BaseOffset, 0, 0, isSealed: false);
    }

    private static void WriteHeader(Span<byte> file, IndexKind kind, long baseOffset, int count, int segmentLength, bool isSealed)
    {
        BinaryPrimitives.WriteUInt32BigEndian(file[MagicOffset..], kind == IndexKind.Offset ? OffsetMagic : TimeMagic);
        file[VersionOffset] = Version;
        file[FlagsOffset] = isSealed ? SealedFlag : (byte)0;
        BinaryPrimitives.WriteUInt16BigEndian(file[EntrySizeOffset..], (ushort)EntrySizeOf(kind));
        BinaryPrimitives.WriteInt64BigEndian(file[BaseOffsetOffset..], baseOffset);
        BinaryPrimitives.WriteInt32BigEndian(file[CountOffset..], count);
        BinaryPrimitives.WriteInt32BigEndian(file[SegmentLengthOffset..], segmentLength);
        BinaryPrimitives.WriteUInt32BigEndian(file[CrcOffset..], isSealed ? Checksum(file, count * EntrySizeOf(kind)) : 0);
        BinaryPrimitives.WriteUInt32BigEndian(file[(CrcOffset + 4)..], 0);
    }

    private static uint Checksum(ReadOnlySpan<byte> file, int entryBytes) =>
        Crc32C.Append(Crc32C.Compute(file[..CrcOffset]), file.Slice(HeaderSize, entryBytes));

    /// <summary>Reads and checks an index file's header without mapping it.</summary>
    private static IndexState Inspect(string path, IndexKind kind, long baseOffset, out int count, out int segmentLength, bool requireExactLength)
    {
        count = 0;
        segmentLength = 0;
        if (!File.Exists(path))
            return IndexState.Invalid;

        byte[] header = new byte[HeaderSize];
        long fileLength;
        using (var stream = new FileStream(path, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete))
        {
            fileLength = stream.Length;
            if (fileLength < HeaderSize)
                return IndexState.Invalid;
            stream.ReadExactly(header);
        }

        var entrySize = EntrySizeOf(kind);
        if (BinaryPrimitives.ReadUInt32BigEndian(header) != (kind == IndexKind.Offset ? OffsetMagic : TimeMagic)
            || header[VersionOffset] != Version
            || BinaryPrimitives.ReadUInt16BigEndian(header.AsSpan(EntrySizeOffset)) != entrySize
            || BinaryPrimitives.ReadInt64BigEndian(header.AsSpan(BaseOffsetOffset)) != baseOffset)
            return IndexState.Invalid;

        var n = BinaryPrimitives.ReadInt32BigEndian(header.AsSpan(CountOffset));
        var expectedLength = HeaderSize + (long)n * entrySize;
        if (n < 0 || expectedLength > fileLength || (requireExactLength && expectedLength != fileLength))
            return IndexState.Invalid;

        count = n;
        if ((header[FlagsOffset] & SealedFlag) == 0)
            return requireExactLength ? IndexState.Invalid : IndexState.Unsealed;

        var all = new byte[expectedLength];
        using (var stream = new FileStream(path, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete))
            stream.ReadExactly(all);
        if (Checksum(all, n * entrySize) != BinaryPrimitives.ReadUInt32BigEndian(header.AsSpan(CrcOffset)))
        {
            count = 0;
            return IndexState.Invalid;
        }

        segmentLength = BinaryPrimitives.ReadInt32BigEndian(header.AsSpan(SegmentLengthOffset));
        return IndexState.Sealed;
    }
}
