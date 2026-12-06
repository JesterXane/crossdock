namespace Crossdock.Messaging.Autoscaling;

/// <summary>Write load of one partition in one second of the load history.</summary>
internal readonly record struct LoadHistoryPoint(long UnixSecond, long Bytes, long Messages);

/// <summary>Moving averages over a window: write bytes per second and messages per second.</summary>
internal readonly record struct LoadRates(double BytesPerSecond, double MessagesPerSecond);

/// <summary>A sampled record: its key hash and its weight in bytes (key, value and headers).</summary>
internal readonly record struct KeySample(ulong Hash, int Bytes);

/// <summary>
/// The write load of one partition: per-second byte and message counts for the last <see cref="HistorySeconds"/>
/// seconds, and a bounded reservoir sample of the key hashes written. Thread-safe; one lock per appended batch.
/// </summary>
/// <remarks>
/// The sample is two reservoirs (Vitter's algorithm R, each at most the topic's key sample size): the current window's and
/// the previous window's. They rotate every window, so the sample always describes the last one to two windows of writes
/// and old keys age out. Keyless records count toward the load but are not sampled: they have no hash.
/// </remarks>
internal sealed class PartitionLoad(int seed)
{
    /// <summary>How much per-second history is kept: 15 minutes (the longest allowed window).</summary>
    public const int HistorySeconds = (int)(Topics.AutoscaleSettings.MaxWindowMs / 1000);

    private readonly Lock _lock = new();
    private readonly long[] _second = new long[HistorySeconds];
    private readonly long[] _bytes = new long[HistorySeconds];
    private readonly long[] _messages = new long[HistorySeconds];
    private readonly Random _random = new(seed);
    private Reservoir _current = new(0);
    private Reservoir _previous = new(0);
    private long _windowStartMs = long.MinValue;

    /// <summary>Records one appended batch: its stored size and, per record, the key hash (null without a key) and size.</summary>
    public void Record(long nowMs, long batchBytes, IReadOnlyList<(ulong? Hash, int Bytes)> records, long windowMs, int sampleSize)
    {
        var second = Math.DivRem(nowMs, 1000, out var rem) - (rem < 0 ? 1 : 0);
        var slot = (int)(((second % HistorySeconds) + HistorySeconds) % HistorySeconds);
        lock (_lock)
        {
            if (_second[slot] != second)
            {
                _second[slot] = second;
                _bytes[slot] = 0;
                _messages[slot] = 0;
            }

            _bytes[slot] += batchBytes;
            _messages[slot] += records.Count;

            if (_windowStartMs == long.MinValue || _current.Capacity != sampleSize)
            {
                // The first write, or a changed sample size: start afresh.
                _previous = new Reservoir(sampleSize);
                _current = new Reservoir(sampleSize);
                _windowStartMs = nowMs;
            }
            else if (nowMs - _windowStartMs >= windowMs)
            {
                // A new window: the current sample becomes the previous one, unless a whole window passed without writes.
                _previous = nowMs - _windowStartMs < 2 * windowMs ? _current : new Reservoir(sampleSize);
                _current = new Reservoir(sampleSize);
                _windowStartMs = nowMs;
            }

            foreach (var (hash, bytes) in records)
            {
                if (hash is { } h)
                    _current.Offer(new KeySample(h, bytes), _random);
            }
        }
    }

    /// <summary>The moving averages over the last <paramref name="windowMs"/> (whole seconds, the current one included).</summary>
    public LoadRates Rates(long nowMs, long windowMs)
    {
        var nowSecond = Math.DivRem(nowMs, 1000, out var rem) - (rem < 0 ? 1 : 0);
        var windowSeconds = (int)Math.Clamp((windowMs + 999) / 1000, 1, HistorySeconds);
        long bytes = 0, messages = 0;
        lock (_lock)
        {
            for (var i = 0; i < HistorySeconds; i++)
            {
                if (_second[i] > nowSecond - windowSeconds && _second[i] <= nowSecond && (_bytes[i] != 0 || _messages[i] != 0))
                {
                    bytes += _bytes[i];
                    messages += _messages[i];
                }
            }
        }

        return new LoadRates((double)bytes / windowSeconds, (double)messages / windowSeconds);
    }

    /// <summary>The sampled key hashes of the current and the previous window.</summary>
    public IReadOnlyList<KeySample> Samples()
    {
        lock (_lock)
            return [.. _previous.Items, .. _current.Items];
    }

    /// <summary>The per-second load history, oldest first: the last <see cref="HistorySeconds"/> seconds up to now, zeros included.</summary>
    public IReadOnlyList<LoadHistoryPoint> History(long nowMs)
    {
        var nowSecond = Math.DivRem(nowMs, 1000, out var rem) - (rem < 0 ? 1 : 0);
        var points = new LoadHistoryPoint[HistorySeconds];
        lock (_lock)
        {
            for (var i = 0; i < HistorySeconds; i++)
            {
                var second = nowSecond - HistorySeconds + 1 + i;
                var slot = (int)(((second % HistorySeconds) + HistorySeconds) % HistorySeconds);
                points[i] = _second[slot] == second
                    ? new LoadHistoryPoint(second, _bytes[slot], _messages[slot])
                    : new LoadHistoryPoint(second, 0, 0);
            }
        }

        return points;
    }

    private sealed class Reservoir(int capacity)
    {
        private readonly List<KeySample> _items = new(Math.Min(capacity, 4096));
        private long _seen;

        public int Capacity => capacity;

        public IReadOnlyList<KeySample> Items => _items;

        public void Offer(KeySample sample, Random random)
        {
            _seen++;
            if (_items.Count < capacity)
            {
                _items.Add(sample);
                return;
            }

            var slot = random.NextInt64(_seen);
            if (slot < capacity)
                _items[(int)slot] = sample;
        }
    }
}
