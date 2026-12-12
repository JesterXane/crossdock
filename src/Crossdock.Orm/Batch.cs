using System.Runtime.CompilerServices;
using System.Text;
using Crossdock.CrossDb.Native;

namespace Crossdock.Orm;

/// <summary>One result batch in DB 27's C ABI layout (wiki CrossDB-C-ABI, "Result batches"; decision 2): the header
/// pointer and how to release it. Views read it in place until it is released.</summary>
public abstract unsafe class OrmBatch : IDisposable
{
    internal readonly crossdb_batch_header* Header;

    /// <summary>A batch at <paramref name="header"/>, a <c>crossdb_batch_header</c> valid until <see cref="Release"/>.</summary>
    protected OrmBatch(nint header)
    {
        if (header == 0)
        {
            throw new ArgumentNullException(nameof(header));
        }
        Header = (crossdb_batch_header*)header;
    }

    /// <summary>Whether the batch has been released. Every view getter checks it (decision 26).</summary>
    public bool Released { get; private set; }

    /// <summary>The batch's rows.</summary>
    public int RowCount
    {
        get
        {
            ThrowIfReleased();
            return checked((int)Header->row_count);
        }
    }

    /// <summary>The batch's columns.</summary>
    public int ColumnCount
    {
        get
        {
            ThrowIfReleased();
            return checked((int)Header->column_count);
        }
    }

    /// <summary>Releases the batch once; later reads throw <see cref="ObjectDisposedException"/>.</summary>
    public void Dispose()
    {
        if (!Released)
        {
            Released = true;
            Release();
        }
        GC.SuppressFinalize(this);
    }

    /// <summary>Gives the batch's memory back (DB 27's <c>crossdb_batch_release</c>, or the in-memory batch's own).</summary>
    protected abstract void Release();

    /// <summary>The bytes of value handle <paramref name="handle"/> (DB 27's <c>crossdb_value_fetch</c>). An in-memory
    /// batch never uses handles; ORM 9's native batch implements it.</summary>
    protected internal virtual ReadOnlySpan<byte> FetchHandle(ulong handle) =>
        throw new NotSupportedException("this batch holds no value handles");

    // For the runtime's tests, which cannot see the native declarations: column c's data and end offsets.
    internal byte* DataOf(int c) => Header->columns[c].data;

    internal ulong* OffsetsOf(int c) => Header->columns[c].offsets;

    internal void ThrowIfReleased()
    {
        if (Released)
        {
            throw new ObjectDisposedException(nameof(OrmBatch), "the batch was released: read views before disposing their rows");
        }
    }
}

/// <summary>A batch whose columns don't match the row type the generated code expects: an executor or engine bug, not
/// a user error.</summary>
public sealed class OrmShapeException : Exception
{
    /// <summary>An exception with <paramref name="message"/>.</summary>
    public OrmShapeException(string message) : base(message)
    {
    }
}

/// <summary>What a generated view or row type implements: the column kinds it expects and how to make one over a
/// batch row.</summary>
/// <typeparam name="TSelf">The view type.</typeparam>
public interface IRowKind<TSelf> where TSelf : IRowKind<TSelf>, allows ref struct
{
    /// <summary>The kinds of the columns, in order.</summary>
    static abstract ReadOnlySpan<ColumnKind> Columns { get; }

    /// <summary>The view of row <paramref name="row"/> of <paramref name="batch"/>.</summary>
    static abstract TSelf Create(BatchReader batch, int row);
}

/// <summary>A table's view, which also makes loaded entities.</summary>
/// <typeparam name="TSelf">The view type.</typeparam>
/// <typeparam name="TEntity">The table's entity.</typeparam>
public interface IEntityRow<TSelf, TEntity> : IRowKind<TSelf> where TSelf : IEntityRow<TSelf, TEntity>, allows ref struct
{
    /// <summary>A loaded entity with the row's values.</summary>
    static abstract TEntity ToEntity(TSelf row);
}

/// <summary>Typed reads of one batch, which generated getters call. Each read checks that the batch is not released
/// (decision 26); the shape was checked when the rows arrived (<see cref="BatchShape"/>).</summary>
public readonly unsafe ref struct BatchReader
{
    private readonly OrmBatch _batch;

    internal BatchReader(OrmBatch batch) => _batch = batch;

    [MethodImpl(MethodImplOptions.AggressiveInlining)]
    private crossdb_column* Col(int c)
    {
        _batch.ThrowIfReleased();
        return _batch.Header->columns + c;
    }

    [MethodImpl(MethodImplOptions.AggressiveInlining)]
    private T Fixed<T>(int c, int r) where T : unmanaged
    {
        var col = Col(c);
        return Unsafe.ReadUnaligned<T>(col->data + (nint)r * col->width);
    }

    /// <summary>Whether row <paramref name="r"/> of column <paramref name="c"/> is NULL.</summary>
    public bool IsNull(int c, int r)
    {
        var col = Col(c);
        return ((col->validity[r >> 6] >> (r & 63)) & 1) == 0;
    }

    /// <summary>A <c>BOOLEAN</c>.</summary>
    public bool Boolean(int c, int r) => Fixed<byte>(c, r) != 0;

    /// <summary>An <c>INT8</c>.</summary>
    public sbyte Int8(int c, int r) => Fixed<sbyte>(c, r);

    /// <summary>An <c>INT16</c>.</summary>
    public short Int16(int c, int r) => Fixed<short>(c, r);

    /// <summary>An <c>INT32</c>.</summary>
    public int Int32(int c, int r) => Fixed<int>(c, r);

    /// <summary>An <c>INT64</c>.</summary>
    public long Int64(int c, int r) => Fixed<long>(c, r);

    /// <summary>An <c>INT128</c>.</summary>
    public Int128 Int128(int c, int r) => Fixed<Int128>(c, r);

    /// <summary>An <c>INT256</c>.</summary>
    public Int256 Int256(int c, int r)
    {
        var w = Fixed<Words4>(c, r);
        return new Int256(w.A, w.B, w.C, w.D);
    }

    /// <summary>A <c>UINT8</c>.</summary>
    public byte UInt8(int c, int r) => Fixed<byte>(c, r);

    /// <summary>A <c>UINT16</c>.</summary>
    public ushort UInt16(int c, int r) => Fixed<ushort>(c, r);

    /// <summary>A <c>UINT32</c>.</summary>
    public uint UInt32(int c, int r) => Fixed<uint>(c, r);

    /// <summary>A <c>UINT64</c>.</summary>
    public ulong UInt64(int c, int r) => Fixed<ulong>(c, r);

    /// <summary>A <c>UINT128</c>.</summary>
    public UInt128 UInt128(int c, int r) => Fixed<UInt128>(c, r);

    /// <summary>A <c>UINT256</c>.</summary>
    public UInt256 UInt256(int c, int r)
    {
        var w = Fixed<Words4>(c, r);
        return new UInt256(w.A, w.B, w.C, w.D);
    }

    /// <summary>A <c>DECIMAL</c> of scale <paramref name="scale"/>: the stored coefficient.</summary>
    public Decimal128 Decimal(int c, int r, byte scale) => new(Fixed<Int128>(c, r), scale);

    /// <summary>A <c>FLOAT16</c>.</summary>
    public Half Float16(int c, int r) => Fixed<Half>(c, r);

    /// <summary>A <c>FLOAT32</c>.</summary>
    public float Float32(int c, int r) => Fixed<float>(c, r);

    /// <summary>A <c>FLOAT64</c>.</summary>
    public double Float64(int c, int r) => Fixed<double>(c, r);

    /// <summary>A <c>FLOAT128</c>.</summary>
    public Float128 Float128(int c, int r) => new(Fixed<UInt128>(c, r));

    /// <summary>A <c>FLOAT256</c>.</summary>
    public Float256 Float256(int c, int r)
    {
        var w = Fixed<Words4>(c, r);
        return new Float256(((UInt128)w.B << 64) | w.A, ((UInt128)w.D << 64) | w.C);
    }

    /// <summary>A <c>DATE</c>: its day number is <see cref="DateOnly.DayNumber"/>.</summary>
    public DateOnly Date(int c, int r) => DateOnly.FromDayNumber(Fixed<int>(c, r));

    /// <summary>A <c>TIME</c>: ticks since midnight.</summary>
    public TimeOnly Time(int c, int r) => new(Fixed<long>(c, r));

    /// <summary>A <c>TIME WITH TIME ZONE</c>: local ticks, then the offset in minutes.</summary>
    public TimeTz TimeTz(int c, int r)
    {
        var v = Fixed<TickOffset>(c, r);
        return new TimeTz(new TimeOnly(v.Ticks), v.Offset);
    }

    /// <summary>A <c>TIMESTAMP</c>: ticks since 0001-01-01, as <see cref="DateTimeKind.Unspecified"/>.</summary>
    public DateTime Timestamp(int c, int r) => new(Fixed<long>(c, r), DateTimeKind.Unspecified);

    /// <summary>A <c>TIMESTAMP WITH TIME ZONE</c>: the UTC instant in ticks and the original offset.</summary>
    public DateTimeOffset TimestampTz(int c, int r)
    {
        var v = Fixed<TickOffset>(c, r);
        var offset = TimeSpan.FromMinutes(v.Offset);
        return new DateTimeOffset(v.Ticks + offset.Ticks, offset);
    }

    /// <summary>An <c>INTERVAL YEAR TO MONTH</c>.</summary>
    public IntervalYm IntervalYm(int c, int r) => new(Fixed<int>(c, r));

    /// <summary>An <c>INTERVAL DAY TO SECOND</c>: signed ticks.</summary>
    public TimeSpan IntervalDs(int c, int r) => new(Fixed<long>(c, r));

    /// <summary>A <c>UUID</c>, stored in RFC 9562 byte order.</summary>
    public Guid Uuid(int c, int r)
    {
        var col = Col(c);
        return new Guid(new ReadOnlySpan<byte>(col->data + (nint)r * 16, 16), bigEndian: true);
    }

    /// <summary>The bytes of a variable-width value, in place: <c>TEXT</c> and <c>JSON</c> as UTF-8,
    /// <c>BINARY</c>, <c>DOCUMENT</c>'s node tree, <c>HIERARCHY</c>'s <c>ord-int</c> codes.</summary>
    public ReadOnlySpan<byte> Bytes(int c, int r)
    {
        var col = Col(c);
        if (col->layout == CrossDbNative.CROSSDB_LAYOUT_HANDLE)
        {
            return _batch.FetchHandle(((ulong*)col->data)[r]);
        }
        var start = r == 0 ? 0UL : col->offsets[r - 1];
        var end = col->offsets[r];
        return new ReadOnlySpan<byte>(col->data + start, checked((int)(end - start)));
    }

    /// <summary>A <c>TEXT</c> or <c>JSON</c> value as a new string.</summary>
    public string String(int c, int r) => Encoding.UTF8.GetString(Bytes(c, r));

    /// <summary>A <c>HIERARCHY</c>, decoded.</summary>
    public Hierarchy Hierarchy(int c, int r) => Crossdock.Orm.Hierarchy.Decode(Bytes(c, r));

    /// <summary>A <c>NODE</c> or <c>EDGE</c>: an index into the batch's node or edge table.</summary>
    public GraphElementRef Element(int c, int r)
    {
        var col = Col(c);
        var index = ((uint*)col->data)[r];
        var table = col->type_code == (byte)OrmKind.Node ? _batch.Header->nodes : _batch.Header->edges;
        var e = table + index;
        return new GraphElementRef(e->graph, e->label, new ReadOnlySpan<byte>(e->key, checked((int)e->key_len)));
    }

    // Read through a pointer cast, so the fields are only assigned by the constructor that C# requires.
    private readonly struct Words4(ulong a, ulong b, ulong c, ulong d)
    {
        public readonly ulong A = a;
        public readonly ulong B = b;
        public readonly ulong C = c;
        public readonly ulong D = d;
    }

    private readonly struct TickOffset(long ticks, short offset)
    {
        public readonly long Ticks = ticks;
        public readonly short Offset = offset;
    }
}

/// <summary>Checks a batch against a row type's columns once, when it arrives (wiki ORM-CSharp-Output, "Views and
/// batches").</summary>
public static unsafe class BatchShape
{
    /// <summary>Throws <see cref="OrmShapeException"/> unless <paramref name="batch"/>'s columns are
    /// <paramref name="kinds"/>, in DB 27's layout, with valid offsets, element indexes and UTF-8.</summary>
    public static void Check(OrmBatch batch, ReadOnlySpan<ColumnKind> kinds)
    {
        if (!BitConverter.IsLittleEndian)
        {
            throw new PlatformNotSupportedException("DB 27's batches are little-endian");
        }
        batch.ThrowIfReleased();
        var h = batch.Header;
        if (h->column_count != (uint)kinds.Length)
        {
            throw new OrmShapeException($"the batch has {h->column_count} columns; the row type has {kinds.Length}");
        }
        if (h->row_count > int.MaxValue)
        {
            throw new OrmShapeException($"the batch has {h->row_count} rows");
        }
        var rows = (int)h->row_count;
        for (var c = 0; c < kinds.Length; c++)
        {
            Column(h, h->columns + c, c, kinds[c], rows);
        }
    }

    private static void Column(crossdb_batch_header* h, crossdb_column* col, int c, ColumnKind kind, int rows)
    {
        void Fail(string what) => throw new OrmShapeException($"column {c} ({kind}): {what}");
        if (col->type_code != (byte)kind.Kind)
        {
            Fail($"type code 0x{col->type_code:X2}");
        }
        var descriptor = new ReadOnlySpan<byte>(col->descriptor, checked((int)col->descriptor_len));
        if (kind.Kind == OrmKind.Decimal && !descriptor.SequenceEqual(kind.Descriptor()))
        {
            Fail($"descriptor {Convert.ToHexString(descriptor)}");
        }
        var layout = kind.Layout;
        var handles = layout == CrossDbNative.CROSSDB_LAYOUT_VARIABLE && col->layout == CrossDbNative.CROSSDB_LAYOUT_HANDLE;
        if (col->layout != layout && !handles)
        {
            Fail($"layout {col->layout}");
        }
        var width = handles ? 8 : kind.Width;
        if (col->width != (uint)width)
        {
            Fail($"width {col->width}");
        }
        if (rows == 0)
        {
            return;
        }
        if (col->validity == null || col->data == null && (width > 0 || col->data_len > 0))
        {
            Fail("missing validity or data");
        }
        if (width > 0 && col->data_len < (ulong)rows * (ulong)width)
        {
            Fail($"data of {col->data_len} bytes for {rows} slots of {width}");
        }
        if (layout == CrossDbNative.CROSSDB_LAYOUT_VARIABLE && !handles)
        {
            if (col->offsets == null)
            {
                Fail("missing offsets");
            }
            var previous = 0UL;
            var text = kind.Kind is OrmKind.Text or OrmKind.Json;
            for (var r = 0; r < rows; r++)
            {
                var end = col->offsets[r];
                if (end < previous || end > col->data_len || end - previous > int.MaxValue)
                {
                    Fail($"offset {end} of row {r}");
                }
                if (text && !System.Text.Unicode.Utf8.IsValid(new ReadOnlySpan<byte>(col->data + previous, (int)(end - previous))))
                {
                    Fail($"row {r} is not valid UTF-8");
                }
                previous = end;
            }
        }
        if (layout == CrossDbNative.CROSSDB_LAYOUT_ELEMENT)
        {
            var count = kind.Kind == OrmKind.Node ? h->node_count : h->edge_count;
            for (var r = 0; r < rows; r++)
            {
                var valid = ((col->validity[r >> 6] >> (r & 63)) & 1) != 0;
                if (valid && ((uint*)col->data)[r] >= count)
                {
                    Fail($"row {r} names element {((uint*)col->data)[r]} of {count}");
                }
            }
        }
    }
}

/// <summary>A query's rows (decision 28): it owns the result, checks every batch against <typeparamref name="TRow"/>
/// once, and releases the batches when disposed.</summary>
/// <typeparam name="TRow">The generated view or row type.</typeparam>
public sealed class Rows<TRow> : IDisposable where TRow : IRowKind<TRow>, allows ref struct
{
    private readonly IOrmResult _result;

    private Rows(IOrmResult result) => _result = result;

    /// <summary>Takes <paramref name="result"/>, checking each batch's shape; a bad batch disposes the result and
    /// throws <see cref="OrmShapeException"/>.</summary>
    public static Rows<TRow> From(IOrmResult result)
    {
        try
        {
            for (var i = 0; i < result.BatchCount; i++)
            {
                BatchShape.Check(result.Batch(i), TRow.Columns);
            }
            return new Rows<TRow>(result);
        }
        catch
        {
            result.Dispose();
            throw;
        }
    }

    /// <summary>The number of batches.</summary>
    public int BatchCount => _result.BatchCount;

    /// <summary>Batch <paramref name="index"/>.</summary>
    public Batch<TRow> this[int index] => new(_result.Batch(index));

    /// <summary>The number of rows in every batch.</summary>
    public long RowCount
    {
        get
        {
            long n = 0;
            for (var i = 0; i < _result.BatchCount; i++)
            {
                n += _result.Batch(i).RowCount;
            }
            return n;
        }
    }

    /// <summary>The batches, in order.</summary>
    public Enumerator GetEnumerator() => new(this);

    /// <summary>Releases every batch. Views read afterwards throw <see cref="ObjectDisposedException"/>.</summary>
    public void Dispose() => _result.Dispose();

    /// <summary>Enumerates the batches.</summary>
    public struct Enumerator
    {
        private readonly Rows<TRow> _rows;
        private int _index;

        internal Enumerator(Rows<TRow> rows)
        {
            _rows = rows;
            _index = -1;
        }

        /// <summary>The current batch.</summary>
        public readonly Batch<TRow> Current => _rows[_index];

        /// <summary>Moves to the next batch.</summary>
        public bool MoveNext() => ++_index < _rows.BatchCount;
    }
}

/// <summary>One batch of a query's rows, enumerable as views.</summary>
/// <typeparam name="TRow">The generated view or row type.</typeparam>
public readonly struct Batch<TRow> where TRow : IRowKind<TRow>, allows ref struct
{
    private readonly OrmBatch _batch;

    internal Batch(OrmBatch batch) => _batch = batch;

    /// <summary>The batch's rows.</summary>
    public int Count => _batch.RowCount;

    /// <summary>The view of row <paramref name="row"/>.</summary>
    public TRow this[int row]
    {
        get
        {
            if ((uint)row >= (uint)Count)
            {
                throw new ArgumentOutOfRangeException(nameof(row));
            }
            return TRow.Create(new BatchReader(_batch), row);
        }
    }

    /// <summary>The rows, in order.</summary>
    public RowEnumerator GetEnumerator() => new(_batch);

    /// <summary>Enumerates a batch's rows as views, allocating nothing.</summary>
    public ref struct RowEnumerator
    {
        private readonly OrmBatch _batch;
        private readonly int _count;
        private int _row;

        internal RowEnumerator(OrmBatch batch)
        {
            _batch = batch;
            _count = batch.RowCount;
            _row = -1;
        }

        /// <summary>The current row's view.</summary>
        public readonly TRow Current => TRow.Create(new BatchReader(_batch), _row);

        /// <summary>Moves to the next row.</summary>
        public bool MoveNext() => ++_row < _count;
    }
}
