namespace Crossdock.Contracts.Wire;

/// <summary>
/// The stable number of a contract field or method parameter, from the contract IDL (ARCH 7a; wiki
/// ARCH-Contract-IDL-Format). <c>arch-idlgen</c> writes it on every member of a generated contract type. The number, not
/// the name, identifies the field to the wire codec (ARCH 7), so a field can be renamed without breaking a peer.
/// Declarations only: no logic lives here. ARCH 2 moves it into the Kernel's package.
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
