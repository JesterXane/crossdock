using System.Buffers.Binary;
using System.Security.Cryptography;

namespace Crossdock.Messaging.Storage;

/// <summary>
/// The compaction key map, after Kafka's SkimpyOffsetMap: a fixed-size open-addressing hash table in one preallocated
/// buffer. Each slot holds the SHA-256 hash of a record key (32 bytes) and the latest offset seen for it (8 bytes); the key
/// itself is never stored, so the memory used is the buffer and nothing else, however large the keys are.
/// </summary>
/// <remarks>
/// <para>
/// Two keys are treated as equal when their SHA-256 hashes are equal, as Kafka does with its hash. SHA-256 is collision
/// resistant (no two different keys with the same hash are known, and finding one by chance or by search takes about 2^128
/// hashes), so a producer cannot make compaction delete another key's records by choosing its keys. Kafka's default, MD5,
/// does not have that property: MD5 collisions can be made in seconds. A non-cryptographic 128-bit hash (xxHash128,
/// MurmurHash3) is faster but has no collision resistance at all against chosen keys. SHA-256 runs on the CPU's SHA
/// instructions where they exist (x64 SHA-NI, ARMv8 SHA2) and allocates nothing.
/// </para>
/// <para>
/// The table holds at most <see cref="LoadFactor"/> of its slots (Kafka's default log.cleaner.io.buffer.load.factor);
/// a full map refuses new keys and the cleaner continues in another pass. Slots are probed by double hashing (a prime
/// slot count, the step taken from other bits of the hash), which keeps probe sequences short at that load. A slot is
/// empty when its stored offset field is 0; offsets are stored plus one.
/// </para>
/// One map is used by one cleaner at a time; it is not thread-safe.
/// </remarks>
internal sealed class OffsetMap
{
    public const int HashBytes = SHA256.HashSizeInBytes;
    public const int EntryBytes = HashBytes + sizeof(long);
    public const double LoadFactor = 0.9;

    /// <summary>The smallest map: room for a few keys, so every pass makes progress.</summary>
    public const long MinBytes = 16 * EntryBytes;

    /// <summary>The largest map one buffer can hold (an array is indexed by int).</summary>
    public static readonly long MaxBytes = (long)Array.MaxLength / EntryBytes * EntryBytes;

    private readonly byte[] _buffer;
    private readonly int _slots;
    private int _usedEnd; // bytes of the buffer that may hold entries since the last clear

    public OffsetMap(long memoryBytes)
    {
        ArgumentOutOfRangeException.ThrowIfLessThan(memoryBytes, MinBytes);
        ArgumentOutOfRangeException.ThrowIfGreaterThan(memoryBytes, MaxBytes);
        _slots = LargestPrimeAtMost((int)(memoryBytes / EntryBytes));
        _buffer = new byte[_slots * EntryBytes];
        Capacity = Math.Max(1, (int)(_slots * LoadFactor));
    }

    /// <summary>Bytes the map holds: its buffer, allocated once.</summary>
    public long MemoryBytes => _buffer.Length;

    /// <summary>The slots in the table (a prime).</summary>
    public int Slots => _slots;

    /// <summary>The most keys the map takes before it reports itself full.</summary>
    public int Capacity { get; }

    /// <summary>The distinct keys in the map.</summary>
    public int Count { get; private set; }

    /// <summary>The most distinct keys the map has held since it was created.</summary>
    public int PeakCount { get; private set; }

    public bool IsFull => Count >= Capacity;

    /// <summary>
    /// Records <paramref name="offset"/> as the latest offset of <paramref name="key"/>. Returns false, changing nothing, when
    /// the key is new and the map is full.
    /// </summary>
    public bool Put(ReadOnlySpan<byte> key, long offset)
    {
        ArgumentOutOfRangeException.ThrowIfNegative(offset);
        Span<byte> hash = stackalloc byte[HashBytes];
        SHA256.HashData(key, hash);
        var slot = Find(hash, out var found);
        if (!found)
        {
            if (IsFull)
                return false;
            hash.CopyTo(_buffer.AsSpan(slot, HashBytes));
            Count++;
            PeakCount = Math.Max(PeakCount, Count);
            _usedEnd = Math.Max(_usedEnd, slot + EntryBytes);
        }

        BinaryPrimitives.WriteInt64LittleEndian(_buffer.AsSpan(slot + HashBytes), offset + 1);
        return true;
    }

    /// <summary>The latest offset recorded for <paramref name="key"/>.</summary>
    public bool TryGet(ReadOnlySpan<byte> key, out long offset)
    {
        Span<byte> hash = stackalloc byte[HashBytes];
        SHA256.HashData(key, hash);
        var slot = Find(hash, out var found);
        offset = found ? BinaryPrimitives.ReadInt64LittleEndian(_buffer.AsSpan(slot + HashBytes)) - 1 : -1;
        return found;
    }

    /// <summary>Empties the map for the next pass, reusing its buffer.</summary>
    public void Clear()
    {
        Array.Clear(_buffer, 0, _usedEnd);
        _usedEnd = 0;
        Count = 0;
    }

    /// <summary>The byte position of the slot holding <paramref name="hash"/>, or of the empty slot where it belongs.</summary>
    private int Find(ReadOnlySpan<byte> hash, out bool found)
    {
        // The hash is uniformly distributed, so any of its bits make a good start and step.
        var start = (int)(BinaryPrimitives.ReadUInt64LittleEndian(hash) % (ulong)_slots);
        var step = _slots == 1 ? 1 : 1 + (int)(BinaryPrimitives.ReadUInt64LittleEndian(hash[8..]) % (ulong)(_slots - 1));
        var index = start;
        for (var probes = 0; probes < _slots; probes++)
        {
            var position = index * EntryBytes;
            if (BinaryPrimitives.ReadInt64LittleEndian(_buffer.AsSpan(position + HashBytes)) == 0)
            {
                found = false;
                return position;
            }

            if (_buffer.AsSpan(position, HashBytes).SequenceEqual(hash))
            {
                found = true;
                return position;
            }

            index += step;
            if (index >= _slots)
                index -= _slots;
        }

        // Unreachable: the load factor keeps empty slots, and a prime slot count makes every step visit every slot.
        throw new InvalidOperationException("The offset map has no empty slot.");
    }

    private static int LargestPrimeAtMost(int n)
    {
        for (var candidate = n; candidate > 2; candidate--)
        {
            if (IsPrime(candidate))
                return candidate;
        }

        return 2;
    }

    private static bool IsPrime(int n)
    {
        if (n % 2 == 0)
            return n == 2;
        for (var divisor = 3; (long)divisor * divisor <= n; divisor += 2)
        {
            if (n % divisor == 0)
                return false;
        }

        return true;
    }
}
