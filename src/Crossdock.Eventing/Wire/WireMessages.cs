using System.Collections.Concurrent;
using System.Reflection;
using Crossdock.Contracts;
using Crossdock.Contracts.Wire;
using Crossdock.Infrastructure.Wire;

namespace Crossdock.Eventing.Wire;

/// <summary>
/// MSG 8: the codec for Contracts types. It reads a type's declarations (<see cref="IWireMessage"/> and
/// <see cref="WireFieldAttribute"/>, in Contracts) and hands them to the codec in Crossdock.Infrastructure.Wire, which knows
/// no Contracts type (Infrastructure references no project). It lives in Eventing (MSG 9) so that request/reply (Messaging)
/// and the outbox and inbox share one registry of layouts and upgrades. Layouts are built once per type and cached; older versions are
/// read through upgrades registered with <see cref="RegisterUpgrade{TOld, TNew}"/>.
/// </summary>
public static class WireMessages
{
    private static readonly WireRegistry Registry = new();
    private static readonly ConcurrentDictionary<Type, IReadOnlyList<(PropertyInfo Property, int Ordinal)>> Fields = new();

    /// <summary>The layout of <typeparamref name="T"/> (built and registered on first use).</summary>
    public static WireSchema SchemaOf<T>() where T : IWireMessage => Cache<T>.Schema;

    public static byte[] Encode<T>(T value) where T : IWireMessage
    {
        ArgumentNullException.ThrowIfNull(value);
        return Cache<T>.Schema.Encode(value);
    }

    /// <summary>Decodes <typeparamref name="T"/> (its own version, or an older one through the registered upgrades).</summary>
    public static Result<T, WireError> Decode<T>(ReadOnlySpan<byte> bytes) where T : IWireMessage =>
        Registry.TryDecode(bytes, Cache<T>.Schema, out var value, out var error)
            ? Result<T, WireError>.Success((T)value!)
            : Result<T, WireError>.Failure(error!);

    /// <summary>
    /// Registers how a message of an older version (<typeparamref name="TOld"/>, the same wire name with a lower version) is
    /// upgraded to <typeparamref name="TNew"/>. Chains of upgrades are followed one version at a time.
    /// </summary>
    public static void RegisterUpgrade<TOld, TNew>(Func<TOld, TNew> upgrade)
        where TOld : IWireMessage
        where TNew : IWireMessage
    {
        ArgumentNullException.ThrowIfNull(upgrade);
        Registry.AddUpgrade(Cache<TOld>.Schema, Cache<TNew>.Schema, old => upgrade((TOld)old)!);
    }

    /// <summary>The wire fields of a type: its public properties marked with <see cref="WireFieldAttribute"/>.</summary>
    public static IReadOnlyList<(PropertyInfo Property, int Ordinal)> FieldsOf(Type type) =>
        Fields.GetOrAdd(type, t => [.. t.GetProperties(BindingFlags.Public | BindingFlags.Instance)
            .Select(p => (Property: p, Attribute: p.GetCustomAttribute<WireFieldAttribute>()))
            .Where(p => p.Attribute is not null)
            .Select(p => (p.Property, p.Attribute!.Ordinal))]);

    private static class Cache<T>
        where T : IWireMessage
    {
        public static readonly WireSchema Schema = Build();

        private static WireSchema Build()
        {
            var schema = WireSchema.Build(T.WireName, T.WireVersion, typeof(T), FieldsOf);
            Registry.Add(schema);
            return schema;
        }
    }
}
