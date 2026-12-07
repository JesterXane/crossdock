namespace Crossdock.Messaging.Groups.Priority;

/// <summary>The priority lanes of a queue (MSG 7). The publisher picks one; <see cref="Normal"/> is the default.</summary>
internal enum PriorityLane : byte
{
    High = 0,
    Normal = 1,
    Low = 2,
}

/// <summary>A set of lanes: the lanes that have a message ready to deliver right now.</summary>
[Flags]
internal enum LaneSet : byte
{
    None = 0,
    High = 1 << PriorityLane.High,
    Normal = 1 << PriorityLane.Normal,
    Low = 1 << PriorityLane.Low,
    All = High | Normal | Low,
}

internal static class LaneSets
{
    public static LaneSet Of(PriorityLane lane) => (LaneSet)(1 << (int)lane);

    public static bool Contains(this LaneSet set, PriorityLane lane) => (set & Of(lane)) != 0;
}

/// <summary>
/// The weights of a queue's three lanes: out of every <see cref="Total"/> deliveries while every lane has a message ready,
/// each lane gets exactly its weight. 4:2:1 by default.
/// </summary>
internal sealed record LaneWeights(int High, int Normal, int Low)
{
    /// <summary>The largest weight of one lane. A cycle is at most three times this long.</summary>
    public const int MaxWeight = 100;

    public static LaneWeights Default { get; } = new(4, 2, 1);

    public int Total => High + Normal + Low;

    public int Of(PriorityLane lane) => lane switch
    {
        PriorityLane.High => High,
        PriorityLane.Normal => Normal,
        PriorityLane.Low => Low,
        _ => throw new ArgumentOutOfRangeException(nameof(lane), lane, null),
    };

    /// <summary>What is wrong with the weights; empty when they are valid (each a whole number from 1 to <see cref="MaxWeight"/>).</summary>
    public IReadOnlyList<string> Validate()
    {
        var problems = new List<string>();
        foreach (var lane in Enum.GetValues<PriorityLane>())
        {
            var weight = Of(lane);
            if (weight is < 1 or > MaxWeight)
                problems.Add($"The {lane.ToString().ToLowerInvariant()} lane's weight must be from 1 to {MaxWeight}; it is {weight}.");
        }

        return problems;
    }
}

/// <summary>
/// The order in which lanes are served: the sequence smooth weighted round robin (nginx's algorithm) produces for the
/// weights, one full period long (<see cref="LaneWeights.Total"/> slots, each lane in exactly its weight of them, spread
/// as evenly as the weights allow). For 4:2:1 it is high, normal, high, low, high, normal, high. Ties go to the higher
/// priority lane, so the first slot is always high's.
/// </summary>
internal sealed class LaneCycle
{
    private readonly PriorityLane[] _slots;

    public LaneCycle(LaneWeights weights)
    {
        var problems = weights.Validate();
        if (problems.Count > 0)
            throw new ArgumentException(string.Join(" ", problems), nameof(weights));
        Weights = weights;
        _slots = Build(weights);
    }

    public LaneWeights Weights { get; }

    public IReadOnlyList<PriorityLane> Slots => _slots;

    public int Length => _slots.Length;

    public PriorityLane this[int slot] => _slots[slot];

    private static PriorityLane[] Build(LaneWeights weights)
    {
        var lanes = Enum.GetValues<PriorityLane>();
        var current = new long[lanes.Length];
        var total = weights.Total;
        var slots = new PriorityLane[total];
        for (var i = 0; i < total; i++)
        {
            var best = -1;
            for (var lane = 0; lane < lanes.Length; lane++)
            {
                current[lane] += weights.Of(lanes[lane]);
                if (best < 0 || current[lane] > current[best])
                    best = lane; // strictly greater: a tie keeps the higher priority lane
            }

            current[best] -= total;
            slots[i] = lanes[best];
        }

        return slots;
    }
}

/// <summary>
/// Picks the lane each delivery comes from: a cursor walks the <see cref="LaneCycle"/>, and each pick takes the first slot
/// at or after the cursor whose lane has a message ready, then moves the cursor past it. Slots of lanes with nothing ready
/// are skipped, so no delivery waits for an empty lane (work-conserving). Not thread-safe: the group runtime calls it
/// under its lock.
/// </summary>
/// <remarks>
/// <para>
/// <b>Fairness bound.</b> A slot of a lane that has a message ready is never skipped, and every pick moves the cursor at
/// least one slot. So over any <c>W</c> consecutive picks (<c>W</c> = the total weight) while a lane has a message ready
/// the whole time, the cursor passes a whole period and that lane gets at least its weight of the picks. With 4:2:1:
/// while every lane has a message ready, every 7 consecutive deliveries are exactly 4 high, 2 normal and 1 low, and low
/// waits at most 6 deliveries; while low alone has one ready, any 7 consecutive deliveries hold at least 1 low.
/// </para>
/// <para>
/// Plain smooth weighted round robin (adding weights only for the lanes that have something ready) does not keep this
/// bound once lanes empty and refill: from some reachable states low waits 8 deliveries. Serving the precomputed period
/// with a cursor keeps the same smooth order and makes the bound exact.
/// </para>
/// </remarks>
internal sealed class LaneScheduler
{
    private readonly LaneCycle _cycle;
    private int _cursor;

    /// <summary>A scheduler whose first pick looks from <paramref name="cursor"/> (high's first slot by default).</summary>
    public LaneScheduler(LaneCycle cycle, int cursor = 0)
    {
        ArgumentOutOfRangeException.ThrowIfNegative(cursor);
        ArgumentOutOfRangeException.ThrowIfGreaterThanOrEqual(cursor, cycle.Length);
        _cycle = cycle;
        _cursor = cursor;
    }

    public LaneCycle Cycle => _cycle;

    /// <summary>The slot the next pick starts looking from.</summary>
    public int Cursor => _cursor;

    /// <summary>The lane to deliver from next, among <paramref name="ready"/>; null when no lane has anything ready.</summary>
    public PriorityLane? Next(LaneSet ready)
    {
        if ((ready & LaneSet.All) == LaneSet.None)
            return null;
        var length = _cycle.Length;
        for (var step = 0; step < length; step++)
        {
            var slot = (_cursor + step) % length;
            var lane = _cycle[slot];
            if (ready.Contains(lane))
            {
                _cursor = (slot + 1) % length;
                return lane;
            }
        }

        return null; // unreachable: every lane has at least one slot
    }

    /// <summary>Starts again at the first slot (high's).</summary>
    public void Reset() => _cursor = 0;
}
