namespace Crossdock.Messaging.Broker;

/// <summary>
/// The broker's UUIDv7 ids (MSG 7): time-ordered by the broker's <see cref="TimeProvider"/>, not the real clock, and
/// strictly increasing. Within one millisecond (common on a test or simulation clock that does not move) the 12-bit
/// <c>rand_a</c> field counts up, so ids made later always sort later, in byte order, as text and by
/// <see cref="Guid.CompareTo(Guid)"/>; after 4096 ids in one millisecond the timestamp moves on by one.
/// </summary>
internal static class BrokerIds
{
    private static readonly Lock Gate = new();
    private static long _lastMs = long.MinValue;
    private static int _counter;

    /// <summary>A new id for now on <paramref name="time"/>.</summary>
    public static Guid New(TimeProvider time)
    {
        ArgumentNullException.ThrowIfNull(time);
        return New(time.GetUtcNow());
    }

    /// <summary>A new id for <paramref name="at"/> (or just after the last id made, when that is later).</summary>
    public static Guid New(DateTimeOffset at)
    {
        long ms;
        int counter;
        lock (Gate)
        {
            ms = at.ToUnixTimeMilliseconds();
            if (ms <= _lastMs)
            {
                ms = _lastMs;
                if (++_counter > 0xFFF)
                {
                    ms++;
                    _counter = 0;
                }
            }
            else
            {
                _counter = 0;
            }

            _lastMs = ms;
            counter = _counter;
        }

        Span<byte> bytes = stackalloc byte[16];
        Guid.CreateVersion7(DateTimeOffset.FromUnixTimeMilliseconds(ms)).TryWriteBytes(bytes, bigEndian: true, out _);
        bytes[6] = (byte)(0x70 | (counter >> 8));
        bytes[7] = (byte)counter;
        return new Guid(bytes, bigEndian: true);
    }
}
