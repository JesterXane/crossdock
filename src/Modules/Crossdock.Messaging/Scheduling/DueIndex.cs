namespace Crossdock.Messaging.Scheduling;

/// <summary>
/// The in-memory time index of scheduled messages (MSG 7): every pending entry by due time, earliest first, and by id.
/// Entries due at the same millisecond come out in the order they were added (the delay log's order), so messages
/// scheduled for one tick are released in the order they were scheduled. Rebuilt from the delay log at startup; nothing
/// here is stored. Not thread-safe: its owner serializes access.
/// </summary>
internal sealed class DueIndex<T>
{
    private readonly SortedSet<(long DueMs, long Sequence)> _byDue = [];
    private readonly Dictionary<Guid, Entry> _byId = [];
    private readonly Dictionary<long, Entry> _bySequence = [];
    private long _nextSequence;

    private sealed record Entry(Guid Id, long DueMs, long Sequence, T Value);

    /// <summary>How many entries are pending.</summary>
    public int Count => _byId.Count;

    /// <summary>The earliest due time; null when nothing is pending.</summary>
    public long? EarliestDueMs => _byDue.Count == 0 ? null : _byDue.Min.DueMs;

    /// <summary>Adds an entry. False when the id is already pending (a rebuild that sees the same entry twice adds it once).</summary>
    public bool Add(Guid id, long dueMs, T value)
    {
        if (_byId.ContainsKey(id))
            return false;
        var sequence = _nextSequence++;
        var entry = new Entry(id, dueMs, sequence, value);
        _byId[id] = entry;
        _bySequence[sequence] = entry;
        _byDue.Add((dueMs, sequence));
        return true;
    }

    /// <summary>Removes a pending entry (cancelled or released). False when it is not pending.</summary>
    public bool Remove(Guid id)
    {
        if (!_byId.Remove(id, out var entry))
            return false;
        _byDue.Remove((entry.DueMs, entry.Sequence));
        _bySequence.Remove(entry.Sequence);
        return true;
    }

    public bool Contains(Guid id) => _byId.ContainsKey(id);

    /// <summary>The pending entry with this id.</summary>
    public bool TryGet(Guid id, out long dueMs, out T value)
    {
        if (_byId.TryGetValue(id, out var entry))
        {
            (dueMs, value) = (entry.DueMs, entry.Value);
            return true;
        }

        (dueMs, value) = (0, default!);
        return false;
    }

    /// <summary>
    /// The entries due at or before <paramref name="nowMs"/>, earliest first (in the order added within one due time), at
    /// most <paramref name="max"/>. They stay pending until <see cref="Remove"/>: the caller removes each once it is released.
    /// </summary>
    public IReadOnlyList<(Guid Id, long DueMs, T Value)> Due(long nowMs, int max = int.MaxValue)
    {
        ArgumentOutOfRangeException.ThrowIfNegativeOrZero(max);
        var due = new List<(Guid, long, T)>();
        foreach (var (dueMs, sequence) in _byDue)
        {
            if (dueMs > nowMs || due.Count >= max)
                break;
            var entry = _bySequence[sequence];
            due.Add((entry.Id, entry.DueMs, entry.Value));
        }

        return due;
    }

    /// <summary>Every pending entry, earliest first.</summary>
    public IReadOnlyList<(Guid Id, long DueMs, T Value)> Pending()
    {
        var all = new List<(Guid, long, T)>(_byId.Count);
        foreach (var (_, sequence) in _byDue)
        {
            var entry = _bySequence[sequence];
            all.Add((entry.Id, entry.DueMs, entry.Value));
        }

        return all;
    }
}
