using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Text;
using Crossdock.CrossDb.Native;

namespace Crossdock.Orm;

/// <summary>Builds a batch laid out exactly as DB 27 lays one out (wiki CrossDB-C-ABI, "Result batches"): 64-byte
/// aligned native memory, a validity bitmask per column, fixed-width slots, end offsets and element tables. For tests
/// and the demo.</summary>
public sealed class MemBatchBuilder
{
    private readonly (string Name, ColumnKind Kind)[] _columns;
    private readonly List<object?[]> _rows = [];

    /// <summary>A batch with <paramref name="columns"/>.</summary>
    public MemBatchBuilder(params (string Name, ColumnKind Kind)[] columns) => _columns = columns;

    /// <summary>Adds a row: one value per column, as its C# type (wiki ORM-CSharp-Output, "Type mapping"), or
    /// <c>null</c> for NULL. A <c>TEXT</c> or <c>JSON</c> value may be a <c>byte[]</c>, to hold bytes that are not
    /// UTF-8.</summary>
    public MemBatchBuilder Row(params object?[] values)
    {
        if (values.Length != _columns.Length)
        {
            throw new ArgumentException($"{values.Length} values for {_columns.Length} columns", nameof(values));
        }
        _rows.Add(values);
        return this;
    }

    /// <summary>The batch. Each call makes a new one, with its own memory.</summary>
    public OrmBatch Build() => MemBatch.Create(_columns, _rows);
}

/// <summary>A batch in native memory that it frees on release.</summary>
internal sealed unsafe class MemBatch : OrmBatch
{
    private readonly List<nint> _blocks;

    private MemBatch(nint header, List<nint> blocks) : base(header) => _blocks = blocks;

    protected override void Release()
    {
        foreach (var b in _blocks)
        {
            NativeMemory.AlignedFree((void*)b);
        }
        _blocks.Clear();
    }

    private static byte* Alloc(List<nint> blocks, ulong bytes)
    {
        var p = (byte*)NativeMemory.AlignedAlloc((nuint)Math.Max(bytes, 1), 64);
        NativeMemory.Clear(p, (nuint)Math.Max(bytes, 1));
        blocks.Add((nint)p);
        return p;
    }

    private static byte* Copy(List<nint> blocks, ReadOnlySpan<byte> bytes)
    {
        var p = Alloc(blocks, (ulong)bytes.Length);
        bytes.CopyTo(new Span<byte>(p, bytes.Length));
        return p;
    }

    public static MemBatch Create((string Name, ColumnKind Kind)[] columns, List<object?[]> rows)
    {
        var blocks = new List<nint>();
        var n = rows.Count;
        var header = (crossdb_batch_header*)Alloc(blocks, (ulong)sizeof(crossdb_batch_header));
        var cols = (crossdb_column*)Alloc(blocks, (ulong)(sizeof(crossdb_column) * Math.Max(columns.Length, 1)));
        var nodes = new List<GraphElement>();
        var edges = new List<GraphElement>();
        for (var c = 0; c < columns.Length; c++)
        {
            var (name, kind) = columns[c];
            var col = cols + c;
            col->size = (uint)sizeof(crossdb_column);
            col->type_code = (byte)kind.Kind;
            col->layout = kind.Layout;
            col->width = (uint)kind.Width;
            var nameBytes = Encoding.UTF8.GetBytes(name);
            col->name = Copy(blocks, nameBytes);
            col->name_len = (ulong)nameBytes.Length;
            var descriptor = kind.Descriptor();
            col->descriptor = Copy(blocks, descriptor);
            col->descriptor_len = (ulong)descriptor.Length;
            var validity = (ulong*)Alloc(blocks, (ulong)(8 * Math.Max((n + 63) / 64, 1)));
            col->validity = validity;
            for (var r = 0; r < n; r++)
            {
                if (rows[r][c] is not null)
                {
                    validity[r >> 6] |= 1UL << (r & 63);
                }
            }
            if (kind.Layout == CrossDbNative.CROSSDB_LAYOUT_VARIABLE)
            {
                var values = new byte[n][];
                ulong total = 0;
                for (var r = 0; r < n; r++)
                {
                    values[r] = VariableBytes(kind, rows[r][c]);
                    total += (ulong)values[r].Length;
                }
                var data = Alloc(blocks, total);
                var offsets = (ulong*)Alloc(blocks, (ulong)(8 * Math.Max(n, 1)));
                ulong at = 0;
                for (var r = 0; r < n; r++)
                {
                    values[r].CopyTo(new Span<byte>(data + at, values[r].Length));
                    at += (ulong)values[r].Length;
                    offsets[r] = at;
                }
                col->data = data;
                col->data_len = total;
                col->offsets = offsets;
            }
            else
            {
                var width = kind.Width;
                var data = Alloc(blocks, (ulong)(width * n));
                for (var r = 0; r < n; r++)
                {
                    var slot = new Span<byte>(data + (nint)r * width, width);
                    if (rows[r][c] is not { } v)
                    {
                        continue;
                    }
                    if (kind.Layout == CrossDbNative.CROSSDB_LAYOUT_ELEMENT)
                    {
                        var table = kind.Kind == OrmKind.Node ? nodes : edges;
                        MemoryMarshal.Write(slot, (uint)table.Count);
                        table.Add((GraphElement)v);
                    }
                    else
                    {
                        WriteFixed(kind, v, slot);
                    }
                }
                col->data = data;
                col->data_len = (ulong)(width * n);
            }
        }
        header->size = (uint)sizeof(crossdb_batch_header);
        header->column_count = (uint)columns.Length;
        header->row_count = (ulong)n;
        header->columns = cols;
        header->nodes = Elements(blocks, nodes);
        header->node_count = (ulong)nodes.Count;
        header->edges = Elements(blocks, edges);
        header->edge_count = (ulong)edges.Count;
        return new MemBatch((nint)header, blocks);
    }

    private static crossdb_element* Elements(List<nint> blocks, List<GraphElement> list)
    {
        var table = (crossdb_element*)Alloc(blocks, (ulong)(sizeof(crossdb_element) * Math.Max(list.Count, 1)));
        for (var i = 0; i < list.Count; i++)
        {
            table[i].graph = list[i].Graph;
            table[i].label = list[i].Label;
            table[i].key = Copy(blocks, list[i].Key);
            table[i].key_len = (ulong)list[i].Key.Length;
        }
        return table;
    }

    private static byte[] VariableBytes(ColumnKind kind, object? v) => v switch
    {
        null => [],
        string s => Encoding.UTF8.GetBytes(s),
        byte[] b => b,
        Hierarchy h => EncodeHierarchy(h),
        _ => throw new ArgumentException($"a {v.GetType().Name} for a {kind} column"),
    };

    private static byte[] EncodeHierarchy(Hierarchy h)
    {
        var out_ = new List<byte>();
        foreach (var v in h.Components)
        {
            var u = v >= 0 ? (ulong)v : ~(ulong)v;
            var n = (64 - System.Numerics.BitOperations.LeadingZeroCount(u) + 7) / 8;
            out_.Add(v >= 0 ? (byte)(0x80 + n) : (byte)(0x7F - n));
            for (var i = n - 1; i >= 0; i--)
            {
                out_.Add((byte)((ulong)v >> (8 * i)));
            }
        }
        return [.. out_];
    }

    private static void WriteFixed(ColumnKind kind, object v, Span<byte> slot)
    {
        switch (kind.Kind, v)
        {
            case (OrmKind.Boolean, bool x): slot[0] = x ? (byte)1 : (byte)0; break;
            case (OrmKind.Int8, sbyte x): MemoryMarshal.Write(slot, x); break;
            case (OrmKind.Int16, short x): MemoryMarshal.Write(slot, x); break;
            case (OrmKind.Int32, int x): MemoryMarshal.Write(slot, x); break;
            case (OrmKind.Int64, long x): MemoryMarshal.Write(slot, x); break;
            case (OrmKind.Int128, Int128 x): MemoryMarshal.Write(slot, x); break;
            case (OrmKind.UInt8, byte x): slot[0] = x; break;
            case (OrmKind.UInt16, ushort x): MemoryMarshal.Write(slot, x); break;
            case (OrmKind.UInt32, uint x): MemoryMarshal.Write(slot, x); break;
            case (OrmKind.UInt64, ulong x): MemoryMarshal.Write(slot, x); break;
            case (OrmKind.UInt128, UInt128 x): MemoryMarshal.Write(slot, x); break;
            case (OrmKind.Int256, Int256 x): Words(slot, x.W0, x.W1, x.W2, x.W3); break;
            case (OrmKind.UInt256, UInt256 x): Words(slot, x.W0, x.W1, x.W2, x.W3); break;
            case (OrmKind.Decimal, Decimal128 x):
                if (x.Scale != kind.Scale)
                {
                    throw new ArgumentException($"a value of scale {x.Scale} for a {kind} column");
                }
                MemoryMarshal.Write(slot, x.Coefficient);
                break;
            case (OrmKind.Float16, Half x): MemoryMarshal.Write(slot, x); break;
            case (OrmKind.Float32, float x): MemoryMarshal.Write(slot, x); break;
            case (OrmKind.Float64, double x): MemoryMarshal.Write(slot, x); break;
            case (OrmKind.Float128, Float128 x): MemoryMarshal.Write(slot, x.Bits); break;
            case (OrmKind.Float256, Float256 x):
                MemoryMarshal.Write(slot, x.Low);
                MemoryMarshal.Write(slot[16..], x.High);
                break;
            case (OrmKind.Date, DateOnly x): MemoryMarshal.Write(slot, x.DayNumber); break;
            case (OrmKind.Time, TimeOnly x): MemoryMarshal.Write(slot, x.Ticks); break;
            case (OrmKind.TimeTz, TimeTz x):
                MemoryMarshal.Write(slot, x.Time.Ticks);
                MemoryMarshal.Write(slot[8..], x.OffsetMinutes);
                break;
            case (OrmKind.Timestamp, DateTime x): MemoryMarshal.Write(slot, x.Ticks); break;
            case (OrmKind.TimestampTz, DateTimeOffset x):
                MemoryMarshal.Write(slot, x.UtcTicks);
                MemoryMarshal.Write(slot[8..], (short)x.TotalOffsetMinutes);
                break;
            case (OrmKind.IntervalYm, IntervalYm x): MemoryMarshal.Write(slot, x.Months); break;
            case (OrmKind.IntervalDs, TimeSpan x): MemoryMarshal.Write(slot, x.Ticks); break;
            case (OrmKind.Uuid, Guid x):
                if (!x.TryWriteBytes(slot, bigEndian: true, out _))
                {
                    throw new UnreachableException();
                }
                break;
            default:
                throw new ArgumentException($"a {v.GetType().Name} for a {kind} column");
        }
    }

    private static void Words(Span<byte> slot, ulong a, ulong b, ulong c, ulong d)
    {
        MemoryMarshal.Write(slot, a);
        MemoryMarshal.Write(slot[8..], b);
        MemoryMarshal.Write(slot[16..], c);
        MemoryMarshal.Write(slot[24..], d);
    }
}

/// <summary>An in-memory executor for tests and the demo: it answers registered run texts with fresh batches and
/// records every call with a copy of its parameters.</summary>
public sealed class MemExecutor : IOrmExecutor
{
    private readonly Dictionary<string, MemBatchBuilder[]> _queries = new(StringComparer.Ordinal);
    private readonly Dictionary<string, long> _changes = new(StringComparer.Ordinal);

    /// <summary>Every call, in order: the run text and a copy of its parameters.</summary>
    public List<(string Text, OrmParam[] Parameters)> Calls { get; } = [];

    /// <summary>Answers <paramref name="text"/> with one batch per builder.</summary>
    public MemExecutor Answer(string text, params MemBatchBuilder[] batches)
    {
        _queries[text] = batches;
        return this;
    }

    /// <summary>Answers the data change <paramref name="text"/> with <paramref name="rows"/> rows affected.</summary>
    public MemExecutor AnswerChange(string text, long rows)
    {
        _changes[text] = rows;
        return this;
    }

    /// <inheritdoc />
    public ValueTask<IOrmResult> QueryAsync(string text, ReadOnlyMemory<OrmParam> parameters, CancellationToken ct)
    {
        ct.ThrowIfCancellationRequested();
        Calls.Add((text, parameters.ToArray()));
        if (!_queries.TryGetValue(text, out var builders))
        {
            throw new InvalidOperationException($"no answer registered for: {text}");
        }
        return ValueTask.FromResult<IOrmResult>(new MemResult([.. builders.Select(b => b.Build())]));
    }

    /// <inheritdoc />
    public ValueTask<long> ChangeAsync(string text, ReadOnlyMemory<OrmParam> parameters, CancellationToken ct)
    {
        ct.ThrowIfCancellationRequested();
        Calls.Add((text, parameters.ToArray()));
        if (!_changes.TryGetValue(text, out var rows))
        {
            throw new InvalidOperationException($"no answer registered for: {text}");
        }
        return ValueTask.FromResult(rows);
    }

    private sealed class MemResult(OrmBatch[] batches) : IOrmResult
    {
        public int BatchCount => batches.Length;

        public OrmBatch Batch(int index) => batches[index];

        public void Dispose()
        {
            foreach (var b in batches)
            {
                b.Dispose();
            }
        }
    }
}
