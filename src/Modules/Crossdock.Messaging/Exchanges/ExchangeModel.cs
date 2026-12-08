using Crossdock.Messaging.Data.Entities;
using Crossdock.Messaging.Groups.Priority;
using Crossdock.Messaging.Storage;
using Crossdock.Messaging.Topics;

namespace Crossdock.Messaging.Exchanges;

/// <summary>How an exchange picks the destinations of a message (RabbitMQ's exchange types).</summary>
internal enum ExchangeType
{
    /// <summary>The binding's routing key equals the message's routing key.</summary>
    Direct,

    /// <summary>The binding's pattern matches the dotted words of the routing key: <c>*</c> one word, <c>#</c> zero or more.</summary>
    Topic,

    /// <summary>The binding's header arguments match the message headers (all, any, all-with-x, any-with-x).</summary>
    Headers,

    /// <summary>Every binding gets every message.</summary>
    Fanout,

    /// <summary>One binding per message, by the xxHash64 of the routing key on a ring weighted by binding weight.</summary>
    ConsistentHash,
}

/// <summary>
/// How a headers binding matches (RabbitMQ 3.10+ semantics): <see cref="All"/> and <see cref="Any"/> ignore arguments whose
/// name starts with <c>x-</c>; the -with-x modes include them.
/// </summary>
internal enum HeaderMatchMode
{
    All,
    Any,
    AllWithX,
    AnyWithX,
}

/// <summary>Names, limits and reference codes of exchanges and queues.</summary>
internal static class ExchangeNames
{
    /// <summary>An exchange's log is the internal topic <c>__exchange.&lt;name&gt;</c>.</summary>
    public const string ExchangeTopicPrefix = TopicNames.ReservedPrefix + "exchange.";

    /// <summary>A queue is the internal topic <c>__queue.&lt;name&gt;</c>.</summary>
    public const string QueueTopicPrefix = TopicNames.ReservedPrefix + "queue.";

    /// <summary>The built-in default exchange: the empty name, as in AMQP. Not stored; its log is the topic <c>__exchange.</c>.</summary>
    public const string DefaultExchange = "";

    /// <summary>The longest exchange name: its log topic's name must fit a topic name (249 characters).</summary>
    public const int MaxExchangeLength = TopicNames.MaxLength - 11;

    /// <summary>The longest queue name: its topic's name must fit a topic name (249 characters).</summary>
    public const int MaxQueueLength = TopicNames.MaxLength - 8;

    /// <summary>The longest binding routing key or pattern, in UTF-8 bytes (AMQP's limit for a routing key).</summary>
    public const int MaxRoutingKeyBytes = 255;

    /// <summary>The largest consistent-hash binding weight (points on the ring).</summary>
    public const int MaxWeight = 1000;

    public static string ExchangeTopic(string exchange) => ExchangeTopicPrefix + exchange;

    public static string QueueTopic(string queue) => QueueTopicPrefix + queue;

    /// <summary>Exchange names use the topic name characters (a-z, A-Z, 0-9, '.', '_', '-'), 1 to 238 of them.</summary>
    public static bool IsValidExchange(string? name) =>
        !string.IsNullOrEmpty(name) && name.Length <= MaxExchangeLength && TopicNames.IsValid(ExchangeTopic(name));

    /// <summary>Queue names use the topic name characters (a-z, A-Z, 0-9, '.', '_', '-'), 1 to 241 of them.</summary>
    public static bool IsValidQueue(string? name) =>
        !string.IsNullOrEmpty(name) && name.Length <= MaxQueueLength && TopicNames.IsValid(QueueTopic(name));

    public static string Code(ExchangeType type) => type switch
    {
        ExchangeType.Direct => ExchangeCodes.Direct,
        ExchangeType.Topic => ExchangeCodes.Topic,
        ExchangeType.Headers => ExchangeCodes.Headers,
        ExchangeType.Fanout => ExchangeCodes.Fanout,
        ExchangeType.ConsistentHash => ExchangeCodes.ConsistentHash,
        _ => throw new ArgumentOutOfRangeException(nameof(type), type, null),
    };

    public static ExchangeType ParseType(string code) => code switch
    {
        ExchangeCodes.Direct => ExchangeType.Direct,
        ExchangeCodes.Topic => ExchangeType.Topic,
        ExchangeCodes.Headers => ExchangeType.Headers,
        ExchangeCodes.Fanout => ExchangeType.Fanout,
        ExchangeCodes.ConsistentHash => ExchangeType.ConsistentHash,
        _ => throw new InvalidOperationException($"Unknown exchange type '{code}'."),
    };

    public static string Code(HeaderMatchMode mode) => mode switch
    {
        HeaderMatchMode.All => ExchangeCodes.All,
        HeaderMatchMode.Any => ExchangeCodes.Any,
        HeaderMatchMode.AllWithX => ExchangeCodes.AllWithX,
        HeaderMatchMode.AnyWithX => ExchangeCodes.AnyWithX,
        _ => throw new ArgumentOutOfRangeException(nameof(mode), mode, null),
    };

    public static HeaderMatchMode ParseMode(string code) => code switch
    {
        ExchangeCodes.All => HeaderMatchMode.All,
        ExchangeCodes.Any => HeaderMatchMode.Any,
        ExchangeCodes.AllWithX => HeaderMatchMode.AllWithX,
        ExchangeCodes.AnyWithX => HeaderMatchMode.AnyWithX,
        _ => throw new InvalidOperationException($"Unknown header match mode '{code}'."),
    };
}

/// <summary>An exchange as declared: its type, its alternate (if any) and the topic that is its log.</summary>
internal sealed record ExchangeDefinition(Guid Id, string Name, ExchangeType Type, Guid TopicId, string? AlternateExchange);

/// <summary>A queue: a name, the MSG 2 topic that holds its pointers and (MSG 7) its lane weights when it has priority lanes.</summary>
internal sealed record QueueDefinition(Guid Id, string Name, Guid TopicId, LaneWeights? Lanes = null)
{
    public string TopicName => ExchangeNames.QueueTopic(Name);
}

/// <summary>Where a binding sends the messages it matches: a queue, or another exchange.</summary>
internal abstract record BindingDestination
{
    public sealed record ToQueue(string Queue) : BindingDestination
    {
        public override string ToString() => $"queue '{Queue}'";
    }

    public sealed record ToExchange(string Exchange) : BindingDestination
    {
        public override string ToString() => $"exchange '{Exchange}'";
    }
}

/// <summary>The rule of a binding. Which kind fits depends on the source exchange's type.</summary>
internal abstract record BindingRule
{
    /// <summary>Direct: an exact routing key. Topic: a pattern of dotted words with <c>*</c> and <c>#</c>.</summary>
    public sealed record RoutingKey(string Pattern) : BindingRule;

    /// <summary>Headers: a match mode and the header arguments (name to value) to match.</summary>
    public sealed record Headers(HeaderMatchMode Mode, IReadOnlyDictionary<string, string> Args) : BindingRule
    {
        public bool Equals(Headers? other) =>
            other is not null && Mode == other.Mode && Args.Count == other.Args.Count
            && Args.All(a => other.Args.TryGetValue(a.Key, out var v) && string.Equals(v, a.Value, StringComparison.Ordinal));

        public override int GetHashCode() => HashCode.Combine(Mode, Args.Count);
    }

    /// <summary>Fanout: no rule.</summary>
    public sealed record Fanout : BindingRule;

    /// <summary>Consistent-hash: the binding's weight, its number of points on the hash ring (1 to 1,000).</summary>
    public sealed record Weight(int Points) : BindingRule;

    /// <summary>
    /// True when two rules name the same binding. The weight of a consistent-hash binding is a property, not part of its
    /// identity: an exchange binds a destination once, whatever its weight.
    /// </summary>
    public bool SameIdentity(BindingRule other) => (this, other) switch
    {
        (Weight, Weight) => true,
        _ => Equals(other),
    };
}

/// <summary>A binding as stored.</summary>
internal sealed record BindingInfo(Guid Id, string Source, BindingDestination Destination, BindingRule Rule, DateTime CreatedAt);

// ---- Commands ----

/// <summary>
/// Declares an exchange. Its log is a new MSG 2 topic with <paramref name="Partitions"/> partitions (routed by the hash of the
/// routing key), <paramref name="Config"/> (whose retention is replaced by the retention hold: only pointer expiry deletes
/// exchange log segments), bounds and auto-scaling. Declaring an exchange that exists with the same type and alternate
/// succeeds and changes nothing.
/// </summary>
internal sealed record DeclareExchange(
    string Name, ExchangeType Type, string? AlternateExchange = null, int Partitions = 1, LogConfig? Config = null,
    PartitionBounds? Bounds = null, AutoscaleSettings? Autoscale = null);

/// <summary>Deletes an exchange and every binding from or to it. Its log stays until no queue pointer references it.</summary>
internal sealed record DeleteExchange(string Name);

/// <summary>
/// Declares a queue: a MSG 2 topic of pointers with <paramref name="Partitions"/> partitions (1 = strictly first-in,
/// first-out), its own retention (<paramref name="Config"/>; compaction is not allowed), bounds and auto-scaling.
/// Declaring a queue that exists with the same configuration (or none given) succeeds and changes nothing.
/// </summary>
/// <remarks>
/// MSG 7: <paramref name="Ttl"/> is the queue's time to live (none when null); <paramref name="Lanes"/> gives the queue three
/// priority lanes with these weights (no lanes when null). Lanes cannot be turned on or off later; see <see cref="ChangeQueue"/>.
/// </remarks>
internal sealed record DeclareQueue(
    string Name, int Partitions = 1, LogConfig? Config = null, PartitionBounds? Bounds = null, AutoscaleSettings? Autoscale = null,
    TimeSpan? Ttl = null, LaneWeights? Lanes = null);

/// <summary>
/// MSG 7: changes a queue's time to live or its lane weights. A null part is left as it is. Weights can change only on a
/// queue declared with lanes: lanes cannot be turned on or off after the queue is declared.
/// </summary>
internal sealed record ChangeQueue(string Name, TtlChange? Ttl = null, LaneWeights? Lanes = null);

/// <summary>Deletes a queue, every binding to it, and its topic. Its pointers stop holding exchange log segments.</summary>
internal sealed record DeleteQueue(string Name);

/// <summary>Binds a destination to a source exchange with a rule. Takes effect for the next message published.</summary>
internal sealed record Bind(string Source, BindingDestination Destination, BindingRule Rule);

/// <summary>Removes the binding with this source, destination and rule (a consistent-hash binding's weight is ignored).</summary>
internal sealed record Unbind(string Source, BindingDestination Destination, BindingRule Rule);

/// <summary>
/// Publishes a message to an exchange (the default exchange is <see cref="ExchangeNames.DefaultExchange"/>). MSG 7:
/// <paramref name="Ttl"/> is the message's time to live (each queue's own TTL also applies: the shorter wins);
/// <paramref name="Lane"/> is its priority lane in queues that have lanes (ignored by queues without lanes).
/// </summary>
internal sealed record PublishToExchange(string Exchange, string RoutingKey, AppendRecord Message, TimeSpan? Ttl = null, PriorityLane? Lane = null);

// ---- Results ----

internal sealed record ExchangeDeleted(Guid Id, string Name);

internal sealed record QueueDeleted(Guid Id, string Name);

/// <summary>Where a routed message's pointer went in one queue.</summary>
internal sealed record RoutedQueue(string Queue, Guid PartitionId, long Offset);

/// <summary>
/// A routed message: stored once at <see cref="ExchangeOffset"/> of partition <see cref="ExchangePartitionId"/> of the log of
/// <see cref="Exchange"/> (the exchange it was published to), with one pointer per queue it reached.
/// <see cref="ViaAlternate"/> is true when the exchange could not route it and its alternate exchange did.
/// </summary>
internal sealed record Routed(string Exchange, Guid ExchangePartitionId, long ExchangeOffset, IReadOnlyList<RoutedQueue> Queues, bool ViaAlternate);

internal enum ExchangeErrorCode
{
    /// <summary>The exchange or queue name is not valid, or names the default exchange where it cannot be used.</summary>
    InvalidName,

    /// <summary>The log configuration, bounds or auto-scaler settings are not valid for an exchange log or a queue.</summary>
    InvalidConfig,

    /// <summary>An exchange or queue with that name exists with different settings.</summary>
    AlreadyExists,

    /// <summary>No exchange has that name.</summary>
    ExchangeNotFound,

    /// <summary>No queue has that name.</summary>
    QueueNotFound,

    /// <summary>The binding rule does not fit the source exchange's type, or is not valid.</summary>
    InvalidRule,

    /// <summary>The same binding (source, destination and rule) exists already.</summary>
    BindingExists,

    /// <summary>No binding has that source, destination and rule.</summary>
    BindingNotFound,

    /// <summary>The exchange-to-exchange binding would make a cycle.</summary>
    Cycle,

    /// <summary>The exchange is another exchange's alternate and cannot be deleted.</summary>
    InUse,

    /// <summary>No queue matched the message, and the alternate exchange (if any) could not route it either. Nothing was stored.</summary>
    Unroutable,

    /// <summary>The message has no value.</summary>
    Empty,

    /// <summary>The message (with its routing key and manifest) does not fit a segment of the exchange log, or its pointer a queue's.</summary>
    RecordTooLarge,

    /// <summary>MSG 7: a header uses a prefix only the broker may set (<c>__ttl.</c>, <c>__lane</c>, <c>__delay.</c>; MSG 8: <c>__rpc.</c>; MSG 9: <c>__event.</c>).</summary>
    ReservedHeader,

    /// <summary>MSG 7: a time to live is not a positive whole number of milliseconds.</summary>
    InvalidTtl,

    /// <summary>MSG 7: the lane weights are not valid.</summary>
    InvalidLanes,

    /// <summary>MSG 7: lanes cannot be turned on or off after a queue is declared.</summary>
    LanesFixed,
}

/// <summary>An expected failure of an exchange, queue or binding command, or of a publish. Nothing was changed when it is returned.</summary>
internal sealed record ExchangeError(ExchangeErrorCode Code, string Message);
