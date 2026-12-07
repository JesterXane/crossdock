using System.Globalization;
using System.Reflection;

namespace Crossdock.Infrastructure.Wire;

/// <summary>How one value is written and read. Encoding a value the layout cannot hold throws <see cref="ArgumentException"/>.</summary>
internal abstract class WireValueCodec
{
    public abstract void Write(WireWriter writer, object? value);

    public abstract object? Read(ref WireReader reader);

    public abstract string Describe();
}

/// <summary>
/// Builds the codec of a type. The supported types and their encodings (format v1):
/// <code>
/// bool                    1 byte: 0 or 1
/// byte, sbyte, int16,     zigzag LEB128 of the value as an int64 (decoding checks the type's range)
/// uint16, int32, uint32,
/// int64
/// double                  8 bytes, IEEE 754, big-endian
/// decimal                 16 bytes: the four int32 of decimal.GetBits, each big-endian
/// string                  unsigned LEB128 byte length, then strict UTF-8
/// Guid                    16 bytes, RFC 9562 order (big-endian)
/// DateTimeOffset          zigzag LEB128 of the Unix time in milliseconds (read back with offset +00:00)
/// DateOnly                zigzag LEB128 of its day number (days since 0001-01-01)
/// TimeSpan                zigzag LEB128 of its ticks (100 ns)
/// enum                    its underlying integer, as above (an undefined value is refused)
/// byte[]                  unsigned LEB128 length, then the bytes
/// T? (value or reference) 1 presence byte (0 absent, 1 present), then T when present
/// T[], List&lt;T&gt;,          unsigned LEB128 count, then each item in enumeration order (read back as a T[] for an
/// IReadOnlyList&lt;T&gt;,          array, otherwise as a List&lt;T&gt;)
/// IList&lt;T&gt;,
/// IReadOnlyCollection&lt;T&gt;
/// a record of wire fields its fields in ordinal order, inline (no name or version of its own)
/// </code>
/// </summary>
internal sealed class WireCodecBuilder(Func<Type, IReadOnlyList<(PropertyInfo Property, int Ordinal)>> fieldsOf)
{
    // One context per builder (one layout build, on one thread): NullabilityInfoContext is not thread-safe.
    private readonly NullabilityInfoContext _nullability = new();

    public RecordCodec Record(Type type, HashSet<Type> visiting)
    {
        if (!visiting.Add(type))
            throw new ArgumentException($"{type.Name} contains itself: a wire layout must be finite.");
        var declared = fieldsOf(type);
        if (declared.Count == 0)
            throw new ArgumentException($"{type.Name} has no wire fields.");
        var duplicate = declared.GroupBy(f => f.Ordinal).FirstOrDefault(g => g.Count() > 1);
        if (duplicate is not null)
            throw new ArgumentException($"{type.Name} has two fields with ordinal {duplicate.Key}.");
        foreach (var (property, ordinal) in declared)
        {
            if (ordinal < 1)
                throw new ArgumentException($"{type.Name}.{property.Name} has an ordinal below 1.");
        }

        var fields = declared.OrderBy(f => f.Ordinal)
            .Select(f => new WireField(f.Ordinal, f.Property, Value(f.Property.PropertyType, _nullability.Create(f.Property), $"{type.Name}.{f.Property.Name}", visiting)))
            .ToList();
        visiting.Remove(type);
        return new RecordCodec(type, fields);
    }

    private WireValueCodec Value(Type type, NullabilityInfo nullability, string where, HashSet<Type> visiting)
    {
        if (Nullable.GetUnderlyingType(type) is { } underlying)
            return new OptionalCodec(Value(underlying, nullability, where, visiting));
        if (!type.IsValueType && nullability.ReadState == NullabilityState.Nullable)
            return new OptionalCodec(NotNull(type, nullability, where, visiting));
        return NotNull(type, nullability, where, visiting);
    }

    private WireValueCodec NotNull(Type type, NullabilityInfo nullability, string where, HashSet<Type> visiting)
    {
        if (type.IsEnum)
            return new EnumCodec(type, Integer(Enum.GetUnderlyingType(type), where));
        if (type == typeof(bool))
            return BoolCodec.Instance;
        if (type == typeof(double))
            return DoubleCodec.Instance;
        if (type == typeof(decimal))
            return DecimalCodec.Instance;
        if (type == typeof(string))
            return StringCodec.Instance;
        if (type == typeof(Guid))
            return GuidCodec.Instance;
        if (type == typeof(DateTimeOffset))
            return DateTimeOffsetCodec.Instance;
        if (type == typeof(DateOnly))
            return DateOnlyCodec.Instance;
        if (type == typeof(TimeSpan))
            return TimeSpanCodec.Instance;
        if (type == typeof(byte[]))
            return BytesCodec.Instance;
        if (IntegerTypes.ContainsKey(type))
            return Integer(type, where);
        if (ListElement(type) is { } element)
        {
            var elementNullability = type.IsArray ? nullability.ElementType! : nullability.GenericTypeArguments[0];
            return new ListCodec(type, element, Value(element, elementNullability, where + "[]", visiting));
        }

        if (!type.IsValueType && fieldsOf(type).Count > 0)
            return Record(type, visiting);
        throw new ArgumentException($"{where} is a {type.Name}: the wire format has no encoding for it.");
    }

    private static readonly Dictionary<Type, (long Min, long Max, string Name)> IntegerTypes = new()
    {
        [typeof(byte)] = (byte.MinValue, byte.MaxValue, "uint8"),
        [typeof(sbyte)] = (sbyte.MinValue, sbyte.MaxValue, "int8"),
        [typeof(short)] = (short.MinValue, short.MaxValue, "int16"),
        [typeof(ushort)] = (ushort.MinValue, ushort.MaxValue, "uint16"),
        [typeof(int)] = (int.MinValue, int.MaxValue, "int32"),
        [typeof(uint)] = (uint.MinValue, uint.MaxValue, "uint32"),
        [typeof(long)] = (long.MinValue, long.MaxValue, "int64"),
    };

    private static IntegerCodec Integer(Type type, string where) =>
        IntegerTypes.TryGetValue(type, out var range)
            ? new IntegerCodec(type, range.Min, range.Max, range.Name)
            : throw new ArgumentException($"{where} is a {type.Name}: the wire format has no encoding for it.");

    private static Type? ListElement(Type type)
    {
        if (type.IsArray && type.GetArrayRank() == 1 && type != typeof(byte[]))
            return type.GetElementType();
        if (!type.IsGenericType)
            return null;
        var definition = type.GetGenericTypeDefinition();
        return definition == typeof(List<>) || definition == typeof(IReadOnlyList<>) || definition == typeof(IList<>) || definition == typeof(IReadOnlyCollection<>)
            ? type.GetGenericArguments()[0]
            : null;
    }
}

internal sealed class BoolCodec : WireValueCodec
{
    public static readonly BoolCodec Instance = new();

    public override void Write(WireWriter writer, object? value) => writer.WriteByte((bool)value! ? (byte)1 : (byte)0);

    public override object? Read(ref WireReader reader) => reader.ReadByte() switch
    {
        0 => false,
        1 => true,
        var other => throw new WireFormatException(WireErrorCode.InvalidValue, $"A bool is 0 or 1, not {other}."),
    };

    public override string Describe() => "bool";
}

internal sealed class IntegerCodec(Type type, long min, long max, string name) : WireValueCodec
{
    public override void Write(WireWriter writer, object? value) => writer.WriteVarInt(Convert.ToInt64(value, CultureInfo.InvariantCulture));

    public override object? Read(ref WireReader reader)
    {
        var value = reader.ReadVarInt();
        if (value < min || value > max)
            throw new WireFormatException(WireErrorCode.InvalidValue, $"{value.ToString(CultureInfo.InvariantCulture)} is out of range for {name}.");
        return Convert.ChangeType(value, type, CultureInfo.InvariantCulture);
    }

    public override string Describe() => name;
}

internal sealed class EnumCodec(Type type, IntegerCodec integer) : WireValueCodec
{
    public override void Write(WireWriter writer, object? value)
    {
        if (!Enum.IsDefined(type, value!))
            throw new ArgumentException($"{value} is not a defined value of {type.Name}.");
        integer.Write(writer, value);
    }

    public override object? Read(ref WireReader reader)
    {
        var number = integer.Read(ref reader)!;
        var value = Enum.ToObject(type, number);
        if (!Enum.IsDefined(type, value))
            throw new WireFormatException(WireErrorCode.InvalidValue, $"{number} is not a defined value of {type.Name}.");
        return value;
    }

    public override string Describe() => $"enum {type.Name} ({integer.Describe()})";
}

internal sealed class DoubleCodec : WireValueCodec
{
    public static readonly DoubleCodec Instance = new();

    public override void Write(WireWriter writer, object? value) => writer.WriteDoubleBigEndian((double)value!);

    public override object? Read(ref WireReader reader) => reader.ReadDoubleBigEndian();

    public override string Describe() => "float64";
}

internal sealed class DecimalCodec : WireValueCodec
{
    public static readonly DecimalCodec Instance = new();

    public override void Write(WireWriter writer, object? value)
    {
        Span<int> bits = stackalloc int[4];
        decimal.GetBits((decimal)value!, bits);
        foreach (var part in bits)
            writer.WriteInt32BigEndian(part);
    }

    public override object? Read(ref WireReader reader)
    {
        Span<int> bits = [reader.ReadInt32BigEndian(), reader.ReadInt32BigEndian(), reader.ReadInt32BigEndian(), reader.ReadInt32BigEndian()];
        try
        {
            return new decimal(bits);
        }
        catch (ArgumentException e)
        {
            throw new WireFormatException(WireErrorCode.InvalidValue, "A decimal's bits are not valid: " + e.Message);
        }
    }

    public override string Describe() => "decimal";
}

internal sealed class StringCodec : WireValueCodec
{
    public static readonly StringCodec Instance = new();

    public override void Write(WireWriter writer, object? value) => writer.WriteString((string)value!);

    public override object? Read(ref WireReader reader) => reader.ReadString();

    public override string Describe() => "string";
}

internal sealed class GuidCodec : WireValueCodec
{
    public static readonly GuidCodec Instance = new();

    public override void Write(WireWriter writer, object? value) => writer.WriteGuid((Guid)value!);

    public override object? Read(ref WireReader reader) => reader.ReadGuid();

    public override string Describe() => "uuid";
}

internal sealed class DateTimeOffsetCodec : WireValueCodec
{
    public static readonly DateTimeOffsetCodec Instance = new();

    public override void Write(WireWriter writer, object? value)
    {
        var at = (DateTimeOffset)value!;
        if (at.UtcTicks % TimeSpan.TicksPerMillisecond != 0)
            throw new ArgumentException($"{at:O} has a fraction of a millisecond; the wire format keeps whole milliseconds.");
        writer.WriteVarInt(at.ToUnixTimeMilliseconds());
    }

    public override object? Read(ref WireReader reader)
    {
        var ms = reader.ReadVarInt();
        try
        {
            return DateTimeOffset.FromUnixTimeMilliseconds(ms);
        }
        catch (ArgumentOutOfRangeException)
        {
            throw new WireFormatException(WireErrorCode.InvalidValue, $"{ms.ToString(CultureInfo.InvariantCulture)} ms is outside the range of a date.");
        }
    }

    public override string Describe() => "timestamp-ms";
}

internal sealed class DateOnlyCodec : WireValueCodec
{
    public static readonly DateOnlyCodec Instance = new();

    public override void Write(WireWriter writer, object? value) => writer.WriteVarInt(((DateOnly)value!).DayNumber);

    public override object? Read(ref WireReader reader)
    {
        var day = reader.ReadVarInt();
        if (day < DateOnly.MinValue.DayNumber || day > DateOnly.MaxValue.DayNumber)
            throw new WireFormatException(WireErrorCode.InvalidValue, $"Day {day.ToString(CultureInfo.InvariantCulture)} is outside the range of a date.");
        return DateOnly.FromDayNumber((int)day);
    }

    public override string Describe() => "date";
}

internal sealed class TimeSpanCodec : WireValueCodec
{
    public static readonly TimeSpanCodec Instance = new();

    public override void Write(WireWriter writer, object? value) => writer.WriteVarInt(((TimeSpan)value!).Ticks);

    public override object? Read(ref WireReader reader) => TimeSpan.FromTicks(reader.ReadVarInt());

    public override string Describe() => "duration-ticks";
}

internal sealed class BytesCodec : WireValueCodec
{
    public static readonly BytesCodec Instance = new();

    public override void Write(WireWriter writer, object? value) => writer.WriteBytes((byte[])value!);

    public override object? Read(ref WireReader reader) => reader.ReadBytes().ToArray();

    public override string Describe() => "bytes";
}

internal sealed class OptionalCodec(WireValueCodec inner) : WireValueCodec
{
    public override void Write(WireWriter writer, object? value)
    {
        if (value is null)
        {
            writer.WriteByte(0);
            return;
        }

        writer.WriteByte(1);
        inner.Write(writer, value);
    }

    public override object? Read(ref WireReader reader) => reader.ReadByte() switch
    {
        0 => null,
        1 => inner.Read(ref reader),
        var other => throw new WireFormatException(WireErrorCode.InvalidValue, $"A presence byte is 0 or 1, not {other}."),
    };

    public override string Describe() => inner.Describe() + "?";
}

internal sealed class ListCodec(Type listType, Type elementType, WireValueCodec element) : WireValueCodec
{
    public override void Write(WireWriter writer, object? value)
    {
        // Enumerated once, through IEnumerable: a list, an array, or any IReadOnlyCollection<T> (a HashSet<T> is not an
        // ICollection). The count is of the items enumerated, so it always matches what is written.
        var items = ((System.Collections.IEnumerable)value!).Cast<object?>().ToList();
        writer.WriteVarUInt((ulong)items.Count);
        foreach (var item in items)
        {
            if (item is null && element is not OptionalCodec)
                throw new ArgumentException($"A list of {elementType.Name} holds a null item; its items are not nullable.");
            element.Write(writer, item);
        }
    }

    public override object? Read(ref WireReader reader)
    {
        var count = reader.ReadLength();
        var array = Array.CreateInstance(elementType, count);
        for (var i = 0; i < count; i++)
            array.SetValue(element.Read(ref reader), i);
        if (listType.IsArray)
            return array;
        var list = (System.Collections.IList)Activator.CreateInstance(typeof(List<>).MakeGenericType(elementType), count)!;
        foreach (var item in array)
            list.Add(item);
        return list;
    }

    public override string Describe() => $"list<{element.Describe()}>";
}

/// <summary>A record of wire fields: its fields in ordinal order. Constructed by the constructor whose parameters are its fields, or by its setters.</summary>
internal sealed class RecordCodec : WireValueCodec
{
    private readonly Type _type;
    private readonly ConstructorInfo? _constructor;
    private readonly int[] _argumentOrder = [];

    public RecordCodec(Type type, IReadOnlyList<WireField> fields)
    {
        _type = type;
        Fields = fields;
        foreach (var constructor in type.GetConstructors().OrderByDescending(c => c.GetParameters().Length))
        {
            var parameters = constructor.GetParameters();
            if (parameters.Length != fields.Count)
                continue;
            var order = new int[parameters.Length];
            var matched = true;
            for (var i = 0; i < parameters.Length && matched; i++)
            {
                var index = fields.ToList().FindIndex(f => string.Equals(f.Property.Name, parameters[i].Name, StringComparison.OrdinalIgnoreCase)
                    && parameters[i].ParameterType == f.Property.PropertyType);
                matched = index >= 0;
                order[i] = index;
            }

            if (matched)
            {
                _constructor = constructor;
                _argumentOrder = order;
                break;
            }
        }

        if (_constructor is null && (type.GetConstructor(Type.EmptyTypes) is null || fields.Any(f => f.Property.SetMethod is null)))
            throw new ArgumentException($"{type.Name} cannot be constructed from its wire fields: give it a constructor whose parameters are exactly its fields, or a parameterless constructor and setters.");
    }

    public IReadOnlyList<WireField> Fields { get; }

    public override void Write(WireWriter writer, object? value)
    {
        foreach (var field in Fields)
        {
            var fieldValue = field.Property.GetValue(value);
            if (fieldValue is null && field.Codec is not OptionalCodec)
                throw new ArgumentException($"{_type.Name}.{field.Property.Name} is null; it is not nullable.");
            field.Codec.Write(writer, fieldValue);
        }
    }

    public override object? Read(ref WireReader reader)
    {
        var values = new object?[Fields.Count];
        for (var i = 0; i < Fields.Count; i++)
            values[i] = Fields[i].Codec.Read(ref reader);
        if (_constructor is not null)
        {
            var arguments = new object?[values.Length];
            for (var i = 0; i < arguments.Length; i++)
                arguments[i] = values[_argumentOrder[i]];
            return _constructor.Invoke(arguments);
        }

        var instance = Activator.CreateInstance(_type)!;
        for (var i = 0; i < Fields.Count; i++)
            Fields[i].Property.SetValue(instance, values[i]);
        return instance;
    }

    public override string Describe() => _type.Name;
}
