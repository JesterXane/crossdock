namespace Crossdock.Contracts.Wire;

/// <summary>
/// A type that travels between modules as bytes (MSG 8): it declares a stable wire name and the version of its field
/// layout. The codec (Crossdock.Infrastructure.Wire) writes a value as the name, the version, then each property marked
/// with <see cref="WireFieldAttribute"/>, in ordinal order. A change to the fields is a new version; the old version stays
/// readable through a registered upgrade. Declarations only: no logic lives here.
/// </summary>
public interface IWireMessage
{
    /// <summary>The stable name: lowercase letters and digits in parts joined by '.' or '-', at most 128 bytes (for example <c>pim.convert-quantity</c>).</summary>
    static abstract string WireName { get; }

    /// <summary>The version of the field layout, from 1.</summary>
    static abstract ushort WireVersion { get; }
}

/// <summary>
/// Marks a property as a field of an <see cref="IWireMessage"/> (or of a record nested in one), at position
/// <paramref name="ordinal"/> in the layout. Ordinals are positive and unique within a type; fields are written in ordinal
/// order, so renaming or reordering properties never changes the bytes.
/// </summary>
[AttributeUsage(AttributeTargets.Property, AllowMultiple = false, Inherited = true)]
public sealed class WireFieldAttribute(int ordinal) : Attribute
{
    public int Ordinal => ordinal;
}
