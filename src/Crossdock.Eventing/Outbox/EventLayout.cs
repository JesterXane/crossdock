using System.Collections;
using System.Collections.Concurrent;
using System.Reflection;
using System.Text;
using Crossdock.Wire.Events;
using Crossdock.Wire.Requests;
using Crossdock.Eventing.Wire;
using Crossdock.Infrastructure.Wire;

namespace Crossdock.Eventing.Outbox;

/// <summary>Why a table of an event's layout exists.</summary>
public enum EventTableKind
{
    /// <summary>The event's own table: one row per event, keyed by the outbox message id.</summary>
    Event,

    /// <summary>A subtype table of an optional (nullable) field: a row only when the value is present (rule 5).</summary>
    Optional,

    /// <summary>A child table of a list field: one row per item, keyed by its parent's key and the item's position.</summary>
    List,
}

/// <summary>A non-key column of an event table: its name and its CLR type (never nullable: optional facts have their own tables).</summary>
public sealed record EventColumn(string Name, Type ClrType);

/// <summary>
/// One table of an event's layout. <see cref="Name"/> is relative: the module's table prefix comes first in the database.
/// Every table's key starts with <c>OutboxMessageId</c>; a list table adds a position column per list level.
/// </summary>
public sealed class EventTable
{
    internal EventTable(string name, EventTableKind kind, IReadOnlyList<string> keyColumns, EventTable? parent)
    {
        Name = name;
        Kind = kind;
        KeyColumns = keyColumns;
        Parent = parent;
    }

    public string Name { get; }

    public EventTableKind Kind { get; }

    public IReadOnlyList<string> KeyColumns { get; }

    /// <summary>The table whose key this one's key extends (null for the event's own table).</summary>
    public EventTable? Parent { get; }

    public List<EventColumn> Columns { get; } = [];

    /// <summary>The position column of a list table (the last key column); null otherwise.</summary>
    public string? PositionColumn => Kind == EventTableKind.List ? KeyColumns[^1] : null;

    internal ValueMap? Content { get; set; }
}

/// <summary>
/// MSG 9: how an event type is stored in an outbox, mapped by convention from its [WireField]s (rule 5: no blobs, no JSON,
/// no nullable columns). Built once per type from its wire layout:
/// <list type="bullet">
/// <item>the event's table <c>outbox_event_&lt;wire name, '.' and '-' as '_'&gt;_v&lt;version&gt;</c>, keyed by <c>OutboxMessageId</c>,
/// one column per scalar field (named as the property); each version has tables of its own, so a row is always read back
/// with the layout it was written with;</item>
/// <item>a nested record's fields inline, as <c>&lt;Field&gt;_&lt;Sub&gt;</c>;</item>
/// <item>a nullable field in a subtype table <c>&lt;table&gt;_&lt;field&gt;</c> with the parent's key, holding a row only when the
/// value is present (a scalar as column <c>Value</c>, a record as its columns);</item>
/// <item>a list field in a child table <c>&lt;table&gt;_&lt;field&gt;</c> keyed by the parent's key and <c>Position</c> (a list in a
/// list adds <c>Position2</c>, and so on), one row per item.</item>
/// </list>
/// The writer splits an event into rows with <see cref="Split"/>; the dispatcher rebuilds it with <see cref="Rebuild"/> and
/// encodes it with the wire codec. Thread-safe once built.
/// </summary>
public sealed class EventLayout
{
    public const string MessageIdColumn = "OutboxMessageId";
    public const string PositionColumn = "Position";
    public const string ValueColumn = "Value";
    public const string AggregateIdField = "AggregateId";
    public const string TablePrefix = "outbox_event_";

    private static readonly ConcurrentDictionary<Type, EventLayout> ByType = new();
    private static readonly ConcurrentDictionary<(string Name, ushort Version), EventLayout> ByName = new();

    private EventLayout(string name, ushort version, Type type, WireSchema schema, IReadOnlyList<EventTable> tables)
    {
        Name = name;
        Version = version;
        Type = type;
        Schema = schema;
        Tables = tables;
    }

    /// <summary>The event's wire name.</summary>
    public string Name { get; }

    public ushort Version { get; }

    public Type Type { get; }

    /// <summary>The event's wire layout (the codec that encodes it at publish time).</summary>
    public WireSchema Schema { get; }

    /// <summary>Every table, parents before children; the first is the event's own table.</summary>
    public IReadOnlyList<EventTable> Tables { get; }

    public EventTable EventTable => Tables[0];

    /// <summary>The layout of <typeparamref name="TEvent"/> (built and registered by wire name and version on first use).</summary>
    public static EventLayout For<TEvent>()
        where TEvent : IEvent
    {
        var layout = ByType.GetOrAdd(typeof(TEvent), _ => Build(TEvent.WireName, TEvent.WireVersion, typeof(TEvent), WireMessages.SchemaOf<TEvent>()));
        var registered = ByName.GetOrAdd((layout.Name, layout.Version), layout);
        if (registered.Type != layout.Type)
            throw new InvalidOperationException($"Event '{layout.Name}' v{layout.Version} is already {registered.Type.Name}; {layout.Type.Name} cannot have the same name and version.");
        return layout;
    }

    /// <summary>The layout registered for a wire name and version (by <see cref="For{TEvent}"/>), or null.</summary>
    public static EventLayout? Find(string name, ushort version) => ByName.GetValueOrDefault((name, version));

    /// <summary>
    /// The event table's name for a wire name and version: <c>outbox_event_</c>, the name with '.' and '-' as '_', and
    /// <c>_v&lt;version&gt;</c> (for example <c>outbox_event_order_placed_v2</c>).
    /// </summary>
    public static string TableName(string wireName, ushort version) =>
        TablePrefix + wireName.Replace('.', '_').Replace('-', '_') + "_v" + version.ToString(System.Globalization.CultureInfo.InvariantCulture);

    /// <summary>
    /// Splits an event into its rows, per table (relative name). Every row holds every column of its table, so the rows are
    /// ready to add as EF property bags.
    /// </summary>
    public IReadOnlyList<(EventTable Table, Dictionary<string, object> Row)> Split(object @event, Guid messageId)
    {
        ArgumentNullException.ThrowIfNull(@event);
        if (!Type.IsInstanceOfType(@event))
            throw new ArgumentException($"Event '{Name}' is a {Type.Name}, not a {@event.GetType().Name}.", nameof(@event));
        var rows = new List<(EventTable, Dictionary<string, object>)>();
        var row = new Dictionary<string, object> { [MessageIdColumn] = messageId };
        rows.Add((EventTable, row));
        EventTable.Content!.Write(@event, row, rows);
        return rows;
    }

    /// <summary>Rebuilds the event from its rows (every row of every table for this message, in any order).</summary>
    public object Rebuild(IReadOnlyDictionary<EventTable, IReadOnlyList<Dictionary<string, object>>> rows)
    {
        ArgumentNullException.ThrowIfNull(rows);
        var own = rows.GetValueOrDefault(EventTable) ?? [];
        if (own.Count != 1)
            throw new InvalidOperationException($"Event '{Name}' has {own.Count} rows in {EventTable.Name}; it needs exactly one.");
        return EventTable.Content!.Read(own[0], rows)!;
    }

    // ---- Building ----

    private static EventLayout Build(string name, ushort version, Type type, WireSchema schema)
    {
        var builder = new LayoutBuilder();
        var eventTable = new EventTable(TableName(name, version), EventTableKind.Event, [MessageIdColumn], null);
        builder.Tables.Add(eventTable);
        var shape = builder.Record(type, $"{type.Name}");
        eventTable.Content = builder.Bind(eventTable, shape, columnPrefix: "", tablePath: eventTable.Name, isContentRoot: false);

        var aggregate = WireMessages.FieldsOf(type).Select(f => f.Property).FirstOrDefault(p => p.Name == AggregateIdField);
        if (aggregate is null || aggregate.PropertyType != typeof(Guid))
            throw new ArgumentException($"Event {type.Name} must have a [WireField] Guid {AggregateIdField}: it is the record key and every consumer reads it.");

        foreach (var table in builder.Tables)
        {
            var names = table.KeyColumns.Concat(table.Columns.Select(c => c.Name)).ToList();
            var duplicate = names.GroupBy(n => n, StringComparer.OrdinalIgnoreCase).FirstOrDefault(g => g.Count() > 1);
            if (duplicate is not null)
                throw new ArgumentException($"Table {table.Name} of event {type.Name} would have two columns named '{duplicate.Key}'; rename the field.");
        }

        var tableNames = builder.Tables.GroupBy(t => t.Name, StringComparer.Ordinal).FirstOrDefault(g => g.Count() > 1);
        if (tableNames is not null)
            throw new ArgumentException($"Event {type.Name} would have two tables named '{tableNames.Key}'; rename a field.");
        return new EventLayout(name, version, type, schema, builder.Tables);
    }

    /// <summary>A property name in snake case, for table names: <c>ShipTo</c> → <c>ship_to</c>, <c>SKUCode</c> → <c>sku_code</c>.</summary>
    public static string Snake(string name)
    {
        var text = new StringBuilder(name.Length + 4);
        for (var i = 0; i < name.Length; i++)
        {
            var c = name[i];
            if (char.IsUpper(c) && i > 0
                && (char.IsLower(name[i - 1]) || char.IsDigit(name[i - 1]) || (i + 1 < name.Length && char.IsLower(name[i + 1]) && char.IsUpper(name[i - 1]))))
                text.Append('_');
            text.Append(char.ToLowerInvariant(c));
        }

        return text.ToString();
    }

    private sealed class LayoutBuilder
    {
        // One context per build, on one thread: NullabilityInfoContext is not thread-safe.
        private readonly NullabilityInfoContext _nullability = new();

        public List<EventTable> Tables { get; } = [];

        public RecordShape Record(Type type, string where)
        {
            var fields = WireMessages.FieldsOf(type).OrderBy(f => f.Ordinal)
                .Select(f => (f.Property, Shape: Value(f.Property.PropertyType, _nullability.Create(f.Property), $"{where}.{f.Property.Name}")))
                .ToList();
            return new RecordShape(type, fields, RecordFactory.For(type, [.. fields.Select(f => f.Property)]));
        }

        private Shape Value(Type type, NullabilityInfo nullability, string where)
        {
            if (Nullable.GetUnderlyingType(type) is { } underlying)
                return new OptionalShape(Value(underlying, nullability, where));
            if (!type.IsValueType && nullability.ReadState == NullabilityState.Nullable)
                return new OptionalShape(NotNull(type, nullability, where));
            return NotNull(type, nullability, where);
        }

        private Shape NotNull(Type type, NullabilityInfo nullability, string where)
        {
            if (IsScalar(type))
                return new ScalarShape(type);
            if (ListElement(type) is { } element)
            {
                var elementNullability = type.IsArray ? nullability.ElementType! : nullability.GenericTypeArguments[0];
                return new ListShape(type, element, Value(element, elementNullability, where + "[]"));
            }

            if (!type.IsValueType && WireMessages.FieldsOf(type).Count > 0)
                return Record(type, where);

            // The wire codec refused the type already when the layout was built; this is a guard against a type it gained later.
            throw new ArgumentException($"{where} is a {type.Name}: an outbox table has no column type for it.");
        }

        /// <summary>
        /// Maps <paramref name="shape"/> into <paramref name="table"/>: a scalar to a column, a record to its fields' columns
        /// (inline), an optional or a list to a table of its own under <paramref name="tablePath"/>.
        /// </summary>
        public ValueMap Bind(EventTable table, Shape shape, string columnPrefix, string tablePath, bool isContentRoot)
        {
            switch (shape)
            {
                case ScalarShape scalar:
                    var column = isContentRoot ? ValueColumn : columnPrefix.TrimEnd('_');
                    table.Columns.Add(new EventColumn(column, scalar.ClrType));
                    return new ColumnMap(column);
                case RecordShape record:
                    var fields = new List<(PropertyInfo, ValueMap)>();
                    foreach (var (property, fieldShape) in record.Fields)
                    {
                        var path = tablePath + "_" + Snake(property.Name);
                        var map = fieldShape switch
                        {
                            ScalarShape => Bind(table, fieldShape, columnPrefix + property.Name + "_", path, isContentRoot: false),
                            RecordShape => Bind(table, fieldShape, columnPrefix + property.Name + "_", path, isContentRoot: false),
                            _ => Child(table, fieldShape, path),
                        };
                        fields.Add((property, map));
                    }

                    return new RecordMap(record, fields);
                default:
                    // An optional or a list as the content of a table (a list of lists, a list of optionals, an optional list).
                    return Child(table, shape, tablePath + (shape is ListShape ? "_items" : "_value"));
            }
        }

        private ValueMap Child(EventTable parent, Shape shape, string name)
        {
            switch (shape)
            {
                case OptionalShape optional:
                {
                    var table = new EventTable(name, EventTableKind.Optional, parent.KeyColumns, parent);
                    Tables.Add(table);
                    table.Content = Bind(table, optional.Inner, "", name, isContentRoot: true);
                    return new OptionalMap(table);
                }

                case ListShape list:
                {
                    var depth = parent.KeyColumns.Count(k => k.StartsWith(PositionColumn, StringComparison.Ordinal)) + 1;
                    var position = depth == 1 ? PositionColumn : PositionColumn + depth.ToString(System.Globalization.CultureInfo.InvariantCulture);
                    var table = new EventTable(name, EventTableKind.List, [.. parent.KeyColumns, position], parent);
                    Tables.Add(table);
                    table.Content = Bind(table, list.Element, "", name, isContentRoot: true);
                    return new ListMap(table, list);
                }

                default:
                    throw new InvalidOperationException($"Only optional and list fields get a table of their own, not {shape}.");
            }
        }

        private static bool IsScalar(Type type) =>
            type.IsEnum || type == typeof(bool) || type == typeof(double) || type == typeof(decimal) || type == typeof(string) || type == typeof(Guid)
            || type == typeof(DateTimeOffset) || type == typeof(DateOnly) || type == typeof(TimeSpan) || type == typeof(byte[])
            || type == typeof(byte) || type == typeof(sbyte) || type == typeof(short) || type == typeof(ushort) || type == typeof(int)
            || type == typeof(uint) || type == typeof(long);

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
}

// ---- Shapes: what a value is ----

internal abstract record Shape;

internal sealed record ScalarShape(Type ClrType) : Shape;

internal sealed record RecordShape(Type ClrType, IReadOnlyList<(PropertyInfo Property, Shape Shape)> Fields, RecordFactory Factory) : Shape;

internal sealed record OptionalShape(Shape Inner) : Shape;

internal sealed record ListShape(Type ListType, Type ElementType, Shape Element) : Shape;

// ---- Maps: where a value goes in rows, and how it comes back ----

/// <summary>Writes a value into rows, and reads it back. <c>row</c> is the row of the table that holds the value's columns.</summary>
internal abstract class ValueMap
{
    public abstract void Write(object value, Dictionary<string, object> row, List<(EventTable, Dictionary<string, object>)> rows);

    public abstract object? Read(Dictionary<string, object> row, IReadOnlyDictionary<EventTable, IReadOnlyList<Dictionary<string, object>>> rows);

    /// <summary>The rows of <paramref name="table"/> whose key starts with the parent row's key.</summary>
    protected static IEnumerable<Dictionary<string, object>> ChildrenOf(
        EventTable table, Dictionary<string, object> parent, IReadOnlyDictionary<EventTable, IReadOnlyList<Dictionary<string, object>>> rows)
    {
        var parentKey = table.Parent!.KeyColumns;
        return (rows.GetValueOrDefault(table) ?? []).Where(r => parentKey.All(k => Equals(r[k], parent[k])));
    }

    protected static Dictionary<string, object> KeyOf(EventTable table, Dictionary<string, object> parent)
    {
        var row = new Dictionary<string, object>();
        foreach (var key in table.Parent!.KeyColumns)
            row[key] = parent[key];
        return row;
    }
}

internal sealed class ColumnMap(string column) : ValueMap
{
    public override void Write(object value, Dictionary<string, object> row, List<(EventTable, Dictionary<string, object>)> rows) => row[column] = value;

    public override object? Read(Dictionary<string, object> row, IReadOnlyDictionary<EventTable, IReadOnlyList<Dictionary<string, object>>> rows) => row[column];
}

internal sealed class RecordMap(RecordShape shape, IReadOnlyList<(PropertyInfo Property, ValueMap Map)> fields) : ValueMap
{
    public override void Write(object value, Dictionary<string, object> row, List<(EventTable, Dictionary<string, object>)> rows)
    {
        foreach (var (property, map) in fields)
        {
            var fieldValue = property.GetValue(value);
            if (fieldValue is null && map is not OptionalMap)
                throw new ArgumentException($"{shape.ClrType.Name}.{property.Name} is null; it is not nullable.");
            if (fieldValue is null)
                continue; // an absent optional has no row
            map.Write(fieldValue, row, rows);
        }
    }

    public override object? Read(Dictionary<string, object> row, IReadOnlyDictionary<EventTable, IReadOnlyList<Dictionary<string, object>>> rows) =>
        shape.Factory.Create([.. fields.Select(f => f.Map.Read(row, rows))]);
}

internal sealed class OptionalMap(EventTable table) : ValueMap
{
    public override void Write(object value, Dictionary<string, object> row, List<(EventTable, Dictionary<string, object>)> rows)
    {
        var child = KeyOf(table, row);
        rows.Add((table, child));
        table.Content!.Write(value, child, rows);
    }

    public override object? Read(Dictionary<string, object> row, IReadOnlyDictionary<EventTable, IReadOnlyList<Dictionary<string, object>>> rows)
    {
        var child = ChildrenOf(table, row, rows).ToList();
        return child.Count switch
        {
            0 => null,
            1 => table.Content!.Read(child[0], rows),
            _ => throw new InvalidOperationException($"{table.Name} has {child.Count} rows for one optional value."),
        };
    }
}

internal sealed class ListMap(EventTable table, ListShape shape) : ValueMap
{
    public override void Write(object value, Dictionary<string, object> row, List<(EventTable, Dictionary<string, object>)> rows)
    {
        var position = 0;
        foreach (var item in (IEnumerable)value)
        {
            if (item is null && shape.Element is not OptionalShape)
                throw new ArgumentException($"A list of {shape.ElementType.Name} holds a null item; its items are not nullable.");
            var child = KeyOf(table, row);
            child[table.PositionColumn!] = position++;
            rows.Add((table, child));
            if (item is not null)
                table.Content!.Write(item, child, rows);
        }
    }

    public override object? Read(Dictionary<string, object> row, IReadOnlyDictionary<EventTable, IReadOnlyList<Dictionary<string, object>>> rows)
    {
        var items = ChildrenOf(table, row, rows).OrderBy(r => (int)r[table.PositionColumn!]).ToList();
        var array = Array.CreateInstance(shape.ElementType, items.Count);
        for (var i = 0; i < items.Count; i++)
        {
            if ((int)items[i][table.PositionColumn!] != i)
                throw new InvalidOperationException($"{table.Name} has a gap at position {i}.");
            array.SetValue(table.Content!.Read(items[i], rows), i);
        }

        if (shape.ListType.IsArray)
            return array;
        var list = (IList)Activator.CreateInstance(typeof(List<>).MakeGenericType(shape.ElementType), items.Count)!;
        foreach (var item in array)
            list.Add(item);
        return list;
    }
}

/// <summary>Constructs a record from its wire fields' values, as the codec does: the constructor whose parameters are exactly its fields, or else its setters.</summary>
internal sealed class RecordFactory
{
    private readonly Type _type;
    private readonly IReadOnlyList<PropertyInfo> _fields;
    private readonly ConstructorInfo? _constructor;
    private readonly int[] _argumentOrder = [];

    private RecordFactory(Type type, IReadOnlyList<PropertyInfo> fields)
    {
        _type = type;
        _fields = fields;
        foreach (var constructor in type.GetConstructors().OrderByDescending(c => c.GetParameters().Length))
        {
            var parameters = constructor.GetParameters();
            if (parameters.Length != fields.Count)
                continue;
            var order = new int[parameters.Length];
            var matched = true;
            for (var i = 0; i < parameters.Length && matched; i++)
            {
                var index = fields.ToList().FindIndex(f => string.Equals(f.Name, parameters[i].Name, StringComparison.OrdinalIgnoreCase) && parameters[i].ParameterType == f.PropertyType);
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

        if (_constructor is null && (type.GetConstructor(Type.EmptyTypes) is null || fields.Any(f => f.SetMethod is null)))
            throw new ArgumentException($"{type.Name} cannot be constructed from its wire fields: give it a constructor whose parameters are exactly its fields, or a parameterless constructor and setters.");
    }

    public static RecordFactory For(Type type, IReadOnlyList<PropertyInfo> fields) => new(type, fields);

    public object Create(object?[] values)
    {
        if (_constructor is not null)
        {
            var arguments = new object?[values.Length];
            for (var i = 0; i < arguments.Length; i++)
                arguments[i] = values[_argumentOrder[i]];
            return _constructor.Invoke(arguments);
        }

        var instance = Activator.CreateInstance(_type)!;
        for (var i = 0; i < _fields.Count; i++)
            _fields[i].SetValue(instance, values[i]);
        return instance;
    }
}
