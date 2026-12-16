namespace Crossdock.Registry;

/// <summary>What applying a delta found.</summary>
public enum Applied
{
    /// <summary>The cache's digest equals the node's.</summary>
    Matches,

    /// <summary>It differs: the client must fetch the full registry.</summary>
    Mismatch,
}

/// <summary>A client's cached view of the registry (wiki ARCH-Registry-Format, "The cache" and "Picking an
/// instance"). Not thread-safe: its owner serializes access.</summary>
public sealed class Cache
{
    private readonly SortedDictionary<string, Instance> _records = new(StringComparer.Ordinal);
    private readonly Dictionary<string, ulong> _counters = new(StringComparer.Ordinal);

    /// <summary>The seed view from a plan's <c>peer</c> lines, until the first fetch: one UP instance per line.</summary>
    public static Cache Seed(IEnumerable<(string Service, string Address)> peers)
    {
        var c = new Cache();
        foreach (var (service, address) in peers)
        {
            var id = $"{service}@{address}";
            c._records[id] = new Instance(id, service, address, "default", "default", "seed", default, 0,
                InstanceStatus.Up, null);
        }
        return c;
    }

    /// <summary>Replaces the cache with a full fetch.</summary>
    public void Replace(IEnumerable<Instance> instances)
    {
        _records.Clear();
        foreach (var i in instances)
            _records[i.Id] = i;
    }

    /// <summary>Applies a delta, then compares the cache's digest with the node's.</summary>
    public Applied Apply(IEnumerable<Instance> changed, IEnumerable<string> removed, ulong nodeDigest)
    {
        foreach (var i in changed)
            _records[i.Id] = _records.TryGetValue(i.Id, out var held) ? Instance.Merge(held, i) : i;
        foreach (var id in removed)
            _records.Remove(id);
        return Digest() == nodeDigest ? Applied.Matches : Applied.Mismatch;
    }

    /// <summary>The digest of the cache.</summary>
    public ulong Digest() => Registry.Digest.Of(_records.Values);

    /// <summary>Every cached record, in id byte order.</summary>
    public IEnumerable<Instance> Records => _records.Values;

    /// <summary>The next UP instance of <paramref name="service"/>, in round robin over its UP instances sorted by id,
    /// or null.</summary>
    public Instance? Pick(string service)
    {
        var up = _records.Values.Where(i => i.Service == service && i.Effective == InstanceStatus.Up).ToList();
        if (up.Count == 0)
            return null;
        _counters.TryGetValue(service, out var n);
        _counters[service] = unchecked(n + 1);
        return up[(int)(n % (ulong)up.Count)];
    }
}

/// <summary>The node a client talks to (wiki "Choosing a node").</summary>
public sealed class NodeChoice
{
    private readonly int _nodes;

    /// <summary>Starts at <c>xxh3_64(key) mod nodes</c>; <paramref name="key"/> is the client's instance id, or its
    /// listen address, or <c>0</c>.</summary>
    public NodeChoice(string key, int nodes)
    {
        ArgumentOutOfRangeException.ThrowIfLessThan(nodes, 1);
        _nodes = nodes;
        Current = (int)(Registry.Digest.Hash(key) % (ulong)nodes);
    }

    /// <summary>The node to call now, by position.</summary>
    public int Current { get; private set; }

    /// <summary>A call to the current node failed: move to the next, wrapping around.</summary>
    public int Failed() => Current = (Current + 1) % _nodes;
}

/// <summary>When a client last fetched successfully, and what that means (wiki "The cache" and "When every node is
/// down"). Times are milliseconds on the client's clock.</summary>
public sealed class Freshness
{
    private ulong? _lastOk;

    /// <summary>A fetch succeeded at <paramref name="now"/>.</summary>
    public void Fetched(ulong now) => _lastOk = now;

    /// <summary>Whether the next fetch must be a full one.</summary>
    public bool NeedsFull(ulong now, ulong deltaRetention) => _lastOk is not { } t || Sub(now, t) > deltaRetention;

    /// <summary>Whether the cache is stale: no fetch succeeded within <paramref name="staleAfter"/>, counted from
    /// <paramref name="since"/> before the first.</summary>
    public bool Stale(ulong now, ulong since, ulong staleAfter) => Sub(now, _lastOk ?? since) > staleAfter;

    private static ulong Sub(ulong a, ulong b) => a > b ? a - b : 0;
}
