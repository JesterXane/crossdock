namespace Crossdock.Orm;

/// <summary>A typed handle to a table (decision 24). The C# dynamic builder that takes handles comes with ORM 9.</summary>
/// <typeparam name="T">The table's generated entity.</typeparam>
public sealed class Table<T>
{
    /// <summary>A handle to table <paramref name="name"/>.</summary>
    public Table(string name) => Name = name;

    /// <summary>The table's schema name.</summary>
    public string Name { get; }

    /// <inheritdoc />
    public override string ToString() => Name;
}

/// <summary>A typed handle to a column.</summary>
/// <typeparam name="T">The table's generated entity.</typeparam>
/// <typeparam name="TValue">The column's entity property type.</typeparam>
public sealed class Column<T, TValue>
{
    /// <summary>A handle to column <paramref name="name"/> of <paramref name="table"/>.</summary>
    public Column(string table, string name, int index, ColumnKind kind, bool nullable)
    {
        Table = table;
        Name = name;
        Index = index;
        Kind = kind;
        Nullable = nullable;
    }

    /// <summary>The table's schema name.</summary>
    public string Table { get; }

    /// <summary>The column's schema name.</summary>
    public string Name { get; }

    /// <summary>The column's position in the table.</summary>
    public int Index { get; }

    /// <summary>The column's kind.</summary>
    public ColumnKind Kind { get; }

    /// <summary>Whether the column is nullable.</summary>
    public bool Nullable { get; }

    /// <summary><c>table.column</c>.</summary>
    public string Qualified => $"{Table}.{Name}";

    /// <inheritdoc />
    public override string ToString() => Qualified;
}

/// <summary>A typed handle to a foreign key.</summary>
/// <typeparam name="T">The referencing table's entity.</typeparam>
/// <typeparam name="TTo">The referenced table's entity.</typeparam>
public sealed class ForeignKey<T, TTo>
{
    /// <summary>A handle to foreign key <paramref name="name"/> from <paramref name="table"/> to
    /// <paramref name="to"/>.</summary>
    public ForeignKey(string name, string table, string to)
    {
        Name = name;
        Table = table;
        To = to;
    }

    /// <summary>The foreign key's schema name.</summary>
    public string Name { get; }

    /// <summary>The referencing table.</summary>
    public string Table { get; }

    /// <summary>The referenced table.</summary>
    public string To { get; }

    /// <inheritdoc />
    public override string ToString() => Name;
}
