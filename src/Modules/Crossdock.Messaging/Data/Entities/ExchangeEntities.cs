namespace Crossdock.Messaging.Data.Entities;

/// <summary>An exchange type (reference table): direct, topic, headers, fanout or consistent-hash.</summary>
internal sealed class ExchangeTypeDefinition
{
    public string Code { get; set; } = "";
}

/// <summary>A match mode of a headers binding (reference table): all, any, all-with-x or any-with-x.</summary>
internal sealed class HeaderMatchModeDefinition
{
    public string Code { get; set; } = "";
}

/// <summary>
/// An exchange. Its log (every message published to it, stored once) is the internal topic <c>__exchange.&lt;name&gt;</c>
/// named by <see cref="ExchangeTopicId"/>. Every exchange is log-backed and durable, so there are no flag columns.
/// </summary>
internal sealed class Exchange
{
    public Guid Id { get; set; }
    public string Name { get; set; } = "";
    public string TypeCode { get; set; } = "";
    public DateTime CreatedAt { get; set; }
    public Guid ExchangeTopicId { get; set; }
}

/// <summary>Subtype: the exchange that receives the messages this exchange cannot route.</summary>
internal sealed class ExchangeAlternate
{
    public Guid ExchangeId { get; set; }
    public Guid AlternateExchangeId { get; set; }
}

/// <summary>A queue: a MSG 2 topic (<c>__queue.&lt;name&gt;</c>) whose records are pointers into exchange logs.</summary>
internal sealed class Queue
{
    public Guid Id { get; set; }
    public string Name { get; set; } = "";
    public Guid TopicId { get; set; }
}

/// <summary>
/// A binding (supertype): a rule on a source exchange that sends matching messages to one destination. Exactly one
/// destination subtype row (queue or exchange) and the rule subtype rows that fit the exchange type complete it; the
/// command enforces both in C# (rule 6 bans triggers).
/// </summary>
internal sealed class Binding
{
    public Guid Id { get; set; }
    public Guid ExchangeId { get; set; }
    public DateTime CreatedAt { get; set; }
}

/// <summary>Destination subtype: the binding sends to a queue.</summary>
internal sealed class BindingQueueTarget
{
    public Guid BindingId { get; set; }
    public Guid QueueId { get; set; }
}

/// <summary>Destination subtype: the binding sends to another exchange (exchange-to-exchange).</summary>
internal sealed class BindingExchangeTarget
{
    public Guid BindingId { get; set; }
    public Guid DestinationExchangeId { get; set; }
}

/// <summary>Rule subtype of direct and topic bindings: an exact routing key (direct) or a pattern (topic).</summary>
internal sealed class BindingRoutingKey
{
    public Guid BindingId { get; set; }
    public string Pattern { get; set; } = "";
}

/// <summary>Rule subtype of headers bindings: the match mode.</summary>
internal sealed class BindingHeaderMode
{
    public Guid BindingId { get; set; }
    public string ModeCode { get; set; } = "";
}

/// <summary>Rule subtype of headers bindings: one header the binding matches, by name and value.</summary>
internal sealed class BindingHeaderArg
{
    public Guid BindingId { get; set; }
    public string Name { get; set; } = "";
    public string Value { get; set; } = "";
}

/// <summary>Rule subtype of consistent-hash bindings: the weight (points on the hash ring).</summary>
internal sealed class BindingWeight
{
    public Guid BindingId { get; set; }
    public int Weight { get; set; }
}

/// <summary>The reference codes of exchange types and header match modes, as seeded by the migration.</summary>
internal static class ExchangeCodes
{
    public const string Direct = "direct";
    public const string Topic = "topic";
    public const string Headers = "headers";
    public const string Fanout = "fanout";
    public const string ConsistentHash = "consistent-hash";

    public const string All = "all";
    public const string Any = "any";
    public const string AllWithX = "all-with-x";
    public const string AnyWithX = "any-with-x";
}
