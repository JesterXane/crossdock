using System.Collections.Concurrent;
using System.Reflection;

namespace Crossdock.Infrastructure.Wire;

/// <summary>A field of a wire layout: its ordinal, the property it reads and writes, and how its value is encoded.</summary>
public sealed class WireField
{
    internal WireField(int ordinal, PropertyInfo property, WireValueCodec codec)
    {
        Ordinal = ordinal;
        Property = property;
        Codec = codec;
    }

    public int Ordinal { get; }

    public PropertyInfo Property { get; }

    internal WireValueCodec Codec { get; }

    /// <summary>The field's encoding, as the wiki's format page names it (for example <c>string?</c> or <c>list&lt;int64&gt;</c>).</summary>
    public string Encoding => Codec.Describe();
}

/// <summary>
/// The fixed field layout of one version of a wire type: its name, its version and its fields in ordinal order. Built once
/// per type from a description of its fields (who reads the declarations is the caller's concern: this code knows no
/// attribute), then used to encode and decode values. Thread-safe once built.
/// </summary>
public sealed class WireSchema
{
    /// <summary>The longest wire name, in UTF-8 bytes.</summary>
    public const int MaxNameBytes = 128;

    private readonly RecordCodec _codec;

    private WireSchema(string name, ushort version, Type type, RecordCodec codec)
    {
        Name = name;
        Version = version;
        Type = type;
        _codec = codec;
    }

    public string Name { get; }

    public ushort Version { get; }

    public Type Type { get; }

    public IReadOnlyList<WireField> Fields => _codec.Fields;

    internal RecordCodec Codec => _codec;

    /// <summary>
    /// Builds the layout of <paramref name="type"/>. <paramref name="fieldsOf"/> gives the wire fields (property and ordinal)
    /// of a type, or none when it is not a record of wire fields; it is asked for <paramref name="type"/> and for every record
    /// type nested in it. Throws <see cref="ArgumentException"/> when the type cannot be encoded: an invalid name or version,
    /// duplicate or non-positive ordinals, a property type the format does not support, or no way to construct it.
    /// </summary>
    public static WireSchema Build(string name, ushort version, Type type, Func<Type, IReadOnlyList<(PropertyInfo Property, int Ordinal)>> fieldsOf)
    {
        ArgumentNullException.ThrowIfNull(type);
        ArgumentNullException.ThrowIfNull(fieldsOf);
        if (NameProblem(name) is { } problem)
            throw new ArgumentException(problem, nameof(name));
        if (version == 0)
            throw new ArgumentException($"Wire type '{name}' has version 0; versions start at 1.", nameof(version));
        var codec = new WireCodecBuilder(fieldsOf).Record(type, []);
        return new WireSchema(name, version, type, codec);
    }

    /// <summary>What is wrong with a wire name; null when it is valid (lowercase letters and digits, in parts joined by '.' or '-').</summary>
    public static string? NameProblem(string? name)
    {
        if (string.IsNullOrEmpty(name))
            return "A wire name cannot be empty.";
        if (name.Length > MaxNameBytes)
            return $"Wire name '{name}' is longer than {MaxNameBytes} bytes.";
        var previousSeparator = true;
        foreach (var c in name)
        {
            var separator = c is '.' or '-';
            if (!separator && c is not ((>= 'a' and <= 'z') or (>= '0' and <= '9')))
                return $"Wire name '{name}' has '{c}': use lowercase letters, digits, '.' and '-'.";
            if (separator && previousSeparator)
                return $"Wire name '{name}' has an empty part.";
            previousSeparator = separator;
        }

        return previousSeparator ? $"Wire name '{name}' ends with a separator." : null;
    }

    /// <summary>Encodes a value of this layout's type: the envelope (format, name, version) then the fields.</summary>
    public byte[] Encode(object value)
    {
        ArgumentNullException.ThrowIfNull(value);
        if (!Type.IsInstanceOfType(value))
            throw new ArgumentException($"Wire type '{Name}' encodes {Type.Name}, not {value.GetType().Name}.", nameof(value));
        var writer = new WireWriter();
        WireEnvelope.Write(writer, Name, Version);
        _codec.Write(writer, value);
        return writer.ToArray();
    }

    /// <summary>Decodes the fields of this layout (after the envelope), and checks that nothing follows them.</summary>
    internal object DecodeBody(ref WireReader reader)
    {
        var value = _codec.Read(ref reader)!;
        if (reader.Remaining != 0)
            throw new WireFormatException(WireErrorCode.TrailingBytes, $"{reader.Remaining} bytes follow the last field of '{Name}' v{Version}.");
        return value;
    }
}

/// <summary>
/// The envelope of every wire message, format version 1:
/// <code>
/// u8      format version   1
/// varint  name length      unsigned LEB128, then the wire name in UTF-8
/// u16     type version     big-endian
/// ...     fields           in ordinal order, with no tags (the type version fixes the layout)
/// </code>
/// </summary>
public static class WireEnvelope
{
    public const byte FormatVersion = 1;

    public static void Write(WireWriter writer, string name, ushort version)
    {
        writer.WriteByte(FormatVersion);
        writer.WriteString(name);
        writer.WriteUInt16BigEndian(version);
    }

    /// <summary>The name and version of a message's envelope, or an error when it is not one.</summary>
    public static bool TryRead(ReadOnlySpan<byte> bytes, out string name, out ushort version, out WireError? error)
    {
        var reader = new WireReader(bytes);
        try
        {
            (name, version) = Read(ref reader);
            error = null;
            return true;
        }
        catch (WireFormatException e)
        {
            (name, version, error) = ("", 0, new WireError(e.Code, e.Message));
            return false;
        }
    }

    internal static (string Name, ushort Version) Read(ref WireReader reader)
    {
        var format = reader.ReadByte();
        if (format != FormatVersion)
            throw new WireFormatException(WireErrorCode.UnknownFormat, $"Wire format {format} is not known; this code reads format {FormatVersion}.");
        var name = reader.ReadString();
        var version = reader.ReadUInt16BigEndian();
        return (name, version);
    }
}

/// <summary>
/// The layouts this process knows, by wire name and version, and the upgrades from older versions: a message written by an
/// older version is decoded with that version's layout and upgraded, step by step, to the version asked for. Thread-safe.
/// </summary>
public sealed class WireRegistry
{
    private readonly ConcurrentDictionary<(string Name, ushort Version), WireSchema> _schemas = new();
    private readonly ConcurrentDictionary<(string Name, ushort FromVersion), (WireSchema To, Func<object, object> Upgrade)> _upgrades = new();

    /// <summary>Adds a layout. Adding the same layout twice does nothing; another layout with the same name and version throws.</summary>
    public void Add(WireSchema schema)
    {
        ArgumentNullException.ThrowIfNull(schema);
        var existing = _schemas.GetOrAdd((schema.Name, schema.Version), schema);
        if (!ReferenceEquals(existing, schema) && existing.Type != schema.Type)
            throw new ArgumentException($"Wire type '{schema.Name}' v{schema.Version} is already {existing.Type.Name}; {schema.Type.Name} cannot have the same name and version.");
    }

    /// <summary>Registers the upgrade of a message of <paramref name="from"/>'s version to <paramref name="to"/>'s (a later version of the same name).</summary>
    public void AddUpgrade(WireSchema from, WireSchema to, Func<object, object> upgrade)
    {
        ArgumentNullException.ThrowIfNull(from);
        ArgumentNullException.ThrowIfNull(to);
        ArgumentNullException.ThrowIfNull(upgrade);
        if (from.Name != to.Name)
            throw new ArgumentException($"An upgrade stays within one wire type; '{from.Name}' and '{to.Name}' differ.");
        if (to.Version <= from.Version)
            throw new ArgumentException($"An upgrade goes to a later version; v{from.Version} to v{to.Version} does not.");
        Add(from);
        Add(to);
        _upgrades[(from.Name, from.Version)] = (to, upgrade);
    }

    /// <summary>
    /// Decodes <paramref name="bytes"/> as <paramref name="target"/>: directly when they are its version, or through the
    /// registered upgrades when they are an older one. Expected failures are returned as a <see cref="WireError"/>.
    /// </summary>
    public bool TryDecode(ReadOnlySpan<byte> bytes, WireSchema target, out object? value, out WireError? error)
    {
        ArgumentNullException.ThrowIfNull(target);
        var reader = new WireReader(bytes);
        try
        {
            var (name, version) = WireEnvelope.Read(ref reader);
            if (name != target.Name)
                throw new WireFormatException(WireErrorCode.WrongType, $"The bytes hold '{name}', not '{target.Name}'.");
            if (version == target.Version)
            {
                value = target.DecodeBody(ref reader);
                error = null;
                return true;
            }

            if (version > target.Version || !_schemas.TryGetValue((name, version), out var layout))
                throw new WireFormatException(WireErrorCode.UnsupportedVersion, $"'{name}' v{version} cannot be read as v{target.Version}: no layout or upgrade is registered for it.");
            var decoded = layout.DecodeBody(ref reader);
            while (layout.Version != target.Version)
            {
                if (!_upgrades.TryGetValue((name, layout.Version), out var step) || step.To.Version > target.Version)
                    throw new WireFormatException(WireErrorCode.UnsupportedVersion, $"'{name}' v{layout.Version} has no upgrade towards v{target.Version}.");
                decoded = step.Upgrade(decoded);
                layout = step.To;
            }

            value = decoded;
            error = null;
            return true;
        }
        catch (WireFormatException e)
        {
            value = null;
            error = new WireError(e.Code, e.Message);
            return false;
        }
    }
}
