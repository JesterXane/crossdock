namespace Crossdock.Orm;

/// <summary>A schema column's DB 23 type. Each value is the type's DB 23 type code, the <c>type_code</c> of a C ABI
/// batch column (wiki CrossDB-C-ABI, "Result batches").</summary>
public enum OrmKind : byte
{
    /// <summary><c>BOOLEAN</c>.</summary>
    Boolean = 0x01,
    /// <summary><c>INT8</c>.</summary>
    Int8 = 0x02,
    /// <summary><c>INT16</c>.</summary>
    Int16 = 0x03,
    /// <summary><c>INT32</c>.</summary>
    Int32 = 0x04,
    /// <summary><c>INT64</c>.</summary>
    Int64 = 0x05,
    /// <summary><c>INT128</c>.</summary>
    Int128 = 0x06,
    /// <summary><c>INT256</c>.</summary>
    Int256 = 0x07,
    /// <summary><c>UINT8</c>.</summary>
    UInt8 = 0x08,
    /// <summary><c>UINT16</c>.</summary>
    UInt16 = 0x09,
    /// <summary><c>UINT32</c>.</summary>
    UInt32 = 0x0A,
    /// <summary><c>UINT64</c>.</summary>
    UInt64 = 0x0B,
    /// <summary><c>UINT128</c>.</summary>
    UInt128 = 0x0C,
    /// <summary><c>UINT256</c>.</summary>
    UInt256 = 0x0D,
    /// <summary><c>DECIMAL(p, s)</c>.</summary>
    Decimal = 0x0E,
    /// <summary><c>FLOAT16</c>.</summary>
    Float16 = 0x0F,
    /// <summary><c>FLOAT32</c>.</summary>
    Float32 = 0x10,
    /// <summary><c>FLOAT64</c>.</summary>
    Float64 = 0x11,
    /// <summary><c>FLOAT128</c>.</summary>
    Float128 = 0x12,
    /// <summary><c>FLOAT256</c>.</summary>
    Float256 = 0x13,
    /// <summary><c>TEXT</c>.</summary>
    Text = 0x14,
    /// <summary><c>BINARY</c>.</summary>
    Binary = 0x15,
    /// <summary><c>DATE</c>.</summary>
    Date = 0x16,
    /// <summary><c>TIME</c>.</summary>
    Time = 0x17,
    /// <summary><c>TIME WITH TIME ZONE</c>.</summary>
    TimeTz = 0x18,
    /// <summary><c>TIMESTAMP</c>.</summary>
    Timestamp = 0x19,
    /// <summary><c>TIMESTAMP WITH TIME ZONE</c>.</summary>
    TimestampTz = 0x1A,
    /// <summary><c>INTERVAL YEAR TO MONTH</c>.</summary>
    IntervalYm = 0x1B,
    /// <summary><c>INTERVAL DAY TO SECOND</c>.</summary>
    IntervalDs = 0x1C,
    /// <summary><c>UUID</c>.</summary>
    Uuid = 0x1D,
    /// <summary><c>JSON</c>.</summary>
    Json = 0x1E,
    /// <summary><c>DOCUMENT</c>.</summary>
    Document = 0x1F,
    /// <summary><c>HIERARCHY</c>.</summary>
    Hierarchy = 0x20,
    /// <summary><c>NODE</c>.</summary>
    Node = 0x21,
    /// <summary><c>EDGE</c>.</summary>
    Edge = 0x22,
}

/// <summary>A column's kind, with a decimal's precision and scale.</summary>
/// <param name="Kind">The DB 23 type.</param>
/// <param name="Precision">A <c>DECIMAL</c>'s precision; 0 otherwise.</param>
/// <param name="Scale">A <c>DECIMAL</c>'s scale; 0 otherwise.</param>
public readonly record struct ColumnKind(OrmKind Kind, byte Precision = 0, byte Scale = 0)
{
    /// <summary>The C ABI layout a batch holds this kind in: fixed-width slots, end offsets, or element indexes. A
    /// variable-width kind may also come as value handles.</summary>
    public byte Layout => Kind switch
    {
        OrmKind.Text or OrmKind.Binary or OrmKind.Json or OrmKind.Document or OrmKind.Hierarchy => 2,
        OrmKind.Node or OrmKind.Edge => 3,
        _ => 1,
    };

    /// <summary>The bytes of one fixed-width slot (4 for an element index); 0 for a variable-width kind (wiki
    /// CrossDB-Storage-Format, "Fixed-width values").</summary>
    public int Width => Kind switch
    {
        OrmKind.Boolean or OrmKind.Int8 or OrmKind.UInt8 => 1,
        OrmKind.Int16 or OrmKind.UInt16 or OrmKind.Float16 => 2,
        OrmKind.Int32 or OrmKind.UInt32 or OrmKind.Float32 or OrmKind.Date or OrmKind.IntervalYm => 4,
        OrmKind.Node or OrmKind.Edge => 4,
        OrmKind.Int64 or OrmKind.UInt64 or OrmKind.Float64 or OrmKind.Time or OrmKind.Timestamp
            or OrmKind.IntervalDs => 8,
        OrmKind.Int128 or OrmKind.UInt128 or OrmKind.Decimal or OrmKind.Float128 or OrmKind.TimeTz
            or OrmKind.TimestampTz or OrmKind.Uuid => 16,
        OrmKind.Int256 or OrmKind.UInt256 or OrmKind.Float256 => 32,
        _ => 0,
    };

    /// <summary>The DB 23 type descriptor: the type code, then a decimal's precision and scale.</summary>
    public byte[] Descriptor() => Kind == OrmKind.Decimal ? [(byte)Kind, Precision, Scale] : [(byte)Kind];

    /// <summary>The kind as CrossQL names it, for messages.</summary>
    public override string ToString() => Kind == OrmKind.Decimal ? $"DECIMAL({Precision}, {Scale})" : Kind.ToString();
}
