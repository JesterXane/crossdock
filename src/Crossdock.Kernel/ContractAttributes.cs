namespace Crossdock.Kernel;

/// <summary>
/// The stable number of a contract field or method parameter, from the contract IDL (ARCH 7a; wiki
/// ARCH-Contract-IDL-Format). <c>arch-idlgen</c> writes it on every member of a generated contract type. The number, not
/// the name, identifies the field to the wire codec (ARCH 7), so a field can be renamed without breaking a peer.
/// Declarations only: no logic lives here. Hand-written in the Kernel (ARCH 2).
/// </summary>
[AttributeUsage(AttributeTargets.Property | AttributeTargets.Parameter, AllowMultiple = false, Inherited = true)]
public sealed class ContractFieldAttribute(int number) : Attribute
{
    /// <summary>From 1 to 65,535, unique within its record or method.</summary>
    public int Number => number;
}

/// <summary>
/// The IDL's <c>@cache(max_age: ...)</c> hint on a contract method: a reply may be reused for
/// <paramref name="maxAgeSeconds"/> seconds (1 to 86,400). <c>arch-idlgen</c> writes it; ARCH 7 reads it.
/// </summary>
[AttributeUsage(AttributeTargets.Method, AllowMultiple = false, Inherited = true)]
public sealed class CacheHintAttribute(int maxAgeSeconds) : Attribute
{
    /// <summary>How long a reply may be reused, in seconds.</summary>
    public int MaxAgeSeconds => maxAgeSeconds;
}

/// <summary>
/// The IDL's <c>@command</c> on a contract method (ARCH 2): the call changes state, and its parameter 1 is an
/// <see cref="IdempotencyKey"/>, so handling it twice with the same key has no extra effect. <c>arch-idlgen</c> writes it.
/// </summary>
[AttributeUsage(AttributeTargets.Method, AllowMultiple = false, Inherited = true)]
public sealed class CommandAttribute : Attribute
{
}

/// <summary>
/// The IDL's <c>@batch</c> on a contract method (contract IDL format 3, ARCH 8): a unary method that takes a list or
/// map, made to be called once for many items. The chatty-interface check (<c>Crossdock.Rpc.Analyzers</c>, CXRPC001)
/// allows calls to it inside a loop. <c>arch-idlgen</c> writes it. Declarations only: no logic lives here.
/// </summary>
[AttributeUsage(AttributeTargets.Method, AllowMultiple = false, Inherited = true)]
public sealed class BatchApiAttribute : Attribute
{
}
