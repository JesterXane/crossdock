using System.Buffers.Binary;
using System.Text;
using Crossdock.Messaging.Storage;
using Crossdock.Messaging.Topics;

namespace Crossdock.Messaging.Exchanges.Routing;

/// <summary>Where a binding leads: a queue or another exchange, by id.</summary>
internal readonly record struct Destination(Guid Id, bool IsExchange)
{
    public static Destination Queue(Guid id) => new(id, false);

    public static Destination Exchange(Guid id) => new(id, true);
}

/// <summary>A binding compiled for routing: its id, its destination and its rule.</summary>
internal sealed record RouteBinding(Guid Id, Destination Destination, BindingRule Rule);

/// <summary>
/// The compiled bindings of one exchange, immutable: a binding change builds a new router, so a publish sees either the old
/// or the new bindings, never half of a change.
/// </summary>
internal abstract class ExchangeRouter
{
    /// <summary>Adds the destinations the message matches to <paramref name="output"/> (a set: each at most once).</summary>
    public abstract void Route(string routingKey, IReadOnlyList<RecordHeader> headers, ISet<Destination> output);

    public static ExchangeRouter Create(ExchangeType type, IReadOnlyList<RouteBinding> bindings) => type switch
    {
        ExchangeType.Direct => new DirectRouter(bindings),
        ExchangeType.Topic => new TopicRouter(bindings),
        ExchangeType.Headers => new HeadersRouter(bindings),
        ExchangeType.Fanout => new FanoutRouter(bindings),
        ExchangeType.ConsistentHash => new ConsistentHashRouter(bindings),
        _ => throw new ArgumentOutOfRangeException(nameof(type), type, null),
    };
}

/// <summary>Direct: a dictionary from routing key to destinations.</summary>
internal sealed class DirectRouter : ExchangeRouter
{
    private readonly Dictionary<string, Destination[]> _byKey;

    public DirectRouter(IReadOnlyList<RouteBinding> bindings) =>
        _byKey = bindings
            .GroupBy(b => ((BindingRule.RoutingKey)b.Rule).Pattern, StringComparer.Ordinal)
            .ToDictionary(g => g.Key, g => g.Select(b => b.Destination).ToArray(), StringComparer.Ordinal);

    public override void Route(string routingKey, IReadOnlyList<RecordHeader> headers, ISet<Destination> output)
    {
        if (_byKey.TryGetValue(routingKey, out var destinations))
        {
            foreach (var destination in destinations)
                output.Add(destination);
        }
    }
}

/// <summary>Topic: a trie of pattern words (see <see cref="TopicTrie{T}"/>).</summary>
internal sealed class TopicRouter : ExchangeRouter
{
    private readonly TopicTrie<Destination> _trie = new();

    public TopicRouter(IReadOnlyList<RouteBinding> bindings)
    {
        foreach (var binding in bindings)
            _trie.Add(((BindingRule.RoutingKey)binding.Rule).Pattern, binding.Destination);
    }

    public override void Route(string routingKey, IReadOnlyList<RecordHeader> headers, ISet<Destination> output) => _trie.Match(routingKey, output);
}

/// <summary>Headers: each binding's arguments are checked against the message headers.</summary>
internal sealed class HeadersRouter(IReadOnlyList<RouteBinding> bindings) : ExchangeRouter
{
    private readonly (BindingRule.Headers Rule, Destination Destination)[] _bindings =
        bindings.Select(b => ((BindingRule.Headers)b.Rule, b.Destination)).ToArray();

    public override void Route(string routingKey, IReadOnlyList<RecordHeader> headers, ISet<Destination> output)
    {
        foreach (var (rule, destination) in _bindings)
        {
            if (HeadersMatcher.Matches(rule, headers))
                output.Add(destination);
        }
    }
}

/// <summary>
/// Header matching, RabbitMQ 3.10+ semantics. An argument matches when the message has a header of that name whose value,
/// as UTF-8, equals the argument's value. <c>all</c> needs every argument to match (no arguments: always a match),
/// <c>any</c> needs one (no arguments: never). The plain modes ignore arguments whose name starts with <c>x-</c>; the
/// -with-x modes include them.
/// </summary>
internal static class HeadersMatcher
{
    public const string ExtensionPrefix = "x-";

    public static bool Matches(BindingRule.Headers rule, IReadOnlyList<RecordHeader> headers)
    {
        var withX = rule.Mode is HeaderMatchMode.AllWithX or HeaderMatchMode.AnyWithX;
        var all = rule.Mode is HeaderMatchMode.All or HeaderMatchMode.AllWithX;
        foreach (var (name, value) in rule.Args)
        {
            if (!withX && name.StartsWith(ExtensionPrefix, StringComparison.Ordinal))
                continue;
            var matched = Has(headers, name, value);
            if (all && !matched)
                return false;
            if (!all && matched)
                return true;
        }

        return all;
    }

    private static bool Has(IReadOnlyList<RecordHeader> headers, string name, string value)
    {
        foreach (var header in headers)
        {
            if (string.Equals(header.Key, name, StringComparison.Ordinal) && header.Value is { } bytes
                && string.Equals(Encoding.UTF8.GetString(bytes), value, StringComparison.Ordinal))
                return true;
        }

        return false;
    }
}

/// <summary>Fanout: every destination.</summary>
internal sealed class FanoutRouter(IReadOnlyList<RouteBinding> bindings) : ExchangeRouter
{
    private readonly Destination[] _destinations = bindings.Select(b => b.Destination).ToArray();

    public override void Route(string routingKey, IReadOnlyList<RecordHeader> headers, ISet<Destination> output)
    {
        foreach (var destination in _destinations)
            output.Add(destination);
    }
}

/// <summary>
/// Consistent-hash: a ring of xxHash64 points. A binding of weight w puts w points on the ring, at the hashes of its id and
/// the point number, so the ring depends only on the bindings, not on their order or the process. A message goes to the
/// first point at or after the xxHash64 of its routing key (wrapping around). Adding or removing a binding moves only the
/// keys whose nearest point changes.
/// </summary>
internal sealed class ConsistentHashRouter : ExchangeRouter
{
    private readonly ulong[] _points;
    private readonly Destination[] _owners;

    public ConsistentHashRouter(IReadOnlyList<RouteBinding> bindings)
    {
        var ring = new List<(ulong Point, Guid BindingId, Destination Destination)>();
        Span<byte> seed = stackalloc byte[20];
        foreach (var binding in bindings)
        {
            var weight = ((BindingRule.Weight)binding.Rule).Points;
            binding.Id.TryWriteBytes(seed, bigEndian: true, out _);
            for (var i = 0; i < weight; i++)
            {
                BinaryPrimitives.WriteInt32BigEndian(seed[16..], i);
                ring.Add((KeyHash.Of(seed), binding.Id, binding.Destination));
            }
        }

        ring.Sort((a, b) => a.Point != b.Point ? a.Point.CompareTo(b.Point) : a.BindingId.CompareTo(b.BindingId));
        _points = ring.Select(r => r.Point).ToArray();
        _owners = ring.Select(r => r.Destination).ToArray();
    }

    public int PointCount => _points.Length;

    public override void Route(string routingKey, IReadOnlyList<RecordHeader> headers, ISet<Destination> output)
    {
        if (_points.Length == 0)
            return;
        output.Add(_owners[Find(KeyHash.Of(Encoding.UTF8.GetBytes(routingKey)))]);
    }

    private int Find(ulong hash)
    {
        var index = Array.BinarySearch(_points, hash);
        if (index < 0)
            index = ~index;
        else
        {
            while (index > 0 && _points[index - 1] == hash)
                index--; // the first of equal points
        }

        return index == _points.Length ? 0 : index;
    }
}
