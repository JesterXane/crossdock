using System.Buffers;
using System.Globalization;

namespace Crossdock.Orm;

/// <summary>What runs a declared query's run text (decision 15). ORM 9 (JAM-966, planned) implements it on CrossDB;
/// <see cref="MemExecutor"/> implements it in memory.</summary>
public interface IOrmExecutor
{
    /// <summary>Runs a query and returns its result batches.</summary>
    ValueTask<IOrmResult> QueryAsync(string text, ReadOnlyMemory<OrmParam> parameters, CancellationToken ct);

    /// <summary>Runs an <c>INSERT</c>, <c>UPDATE</c>, <c>DELETE</c> or <c>MERGE</c> and returns the rows affected.</summary>
    ValueTask<long> ChangeAsync(string text, ReadOnlyMemory<OrmParam> parameters, CancellationToken ct);
}

/// <summary>A query's result: its batches, released together.</summary>
public interface IOrmResult : IDisposable
{
    /// <summary>The number of batches.</summary>
    int BatchCount { get; }

    /// <summary>Batch <paramref name="index"/>.</summary>
    OrmBatch Batch(int index);
}

/// <summary>One query parameter (decision 23): NULL, or a value of one kind, held inline (text, bytes and the 256-bit
/// kinds by reference).</summary>
public readonly struct OrmParam : IEquatable<OrmParam>
{
    private readonly UInt128 _bits;
    private readonly object? _ref;
    private readonly byte _scale;

    private OrmParam(OrmKind kind, UInt128 bits, object? reference = null, byte scale = 0)
    {
        Kind = kind;
        _bits = bits;
        _ref = reference;
        _scale = scale;
    }

    /// <summary>The value's kind; meaningless for NULL.</summary>
    public OrmKind Kind { get; }

    /// <summary>Whether the parameter is NULL.</summary>
    public bool IsNull => Kind == 0;

    /// <summary>The NULL parameter.</summary>
    public static OrmParam Null => default;

    private static OrmParam Of<T>(OrmKind kind, T? v, Func<T, UInt128> bits) where T : struct =>
        v is { } x ? new OrmParam(kind, bits(x)) : Null;

    /// <summary>A <c>BOOLEAN</c>, or NULL.</summary>
    public static OrmParam Boolean(bool? v) => Of(OrmKind.Boolean, v, x => x ? 1u : 0u);

    /// <summary>An <c>INT8</c>, or NULL.</summary>
    public static OrmParam Int8(sbyte? v) => Of(OrmKind.Int8, v, x => (UInt128)(Int128)x);

    /// <summary>An <c>INT16</c>, or NULL.</summary>
    public static OrmParam Int16(short? v) => Of(OrmKind.Int16, v, x => (UInt128)(Int128)x);

    /// <summary>An <c>INT32</c>, or NULL.</summary>
    public static OrmParam Int32(int? v) => Of(OrmKind.Int32, v, x => (UInt128)(Int128)x);

    /// <summary>An <c>INT64</c>, or NULL.</summary>
    public static OrmParam Int64(long? v) => Of(OrmKind.Int64, v, x => (UInt128)(Int128)x);

    /// <summary>An <c>INT128</c>, or NULL.</summary>
    public static OrmParam Int128(Int128? v) => Of(OrmKind.Int128, v, x => (UInt128)x);

    /// <summary>An <c>INT256</c>, or NULL.</summary>
    public static OrmParam Int256(Int256? v) => v is { } x ? new OrmParam(OrmKind.Int256, 0, x) : Null;

    /// <summary>A <c>UINT8</c>, or NULL.</summary>
    public static OrmParam UInt8(byte? v) => Of(OrmKind.UInt8, v, x => x);

    /// <summary>A <c>UINT16</c>, or NULL.</summary>
    public static OrmParam UInt16(ushort? v) => Of(OrmKind.UInt16, v, x => x);

    /// <summary>A <c>UINT32</c>, or NULL.</summary>
    public static OrmParam UInt32(uint? v) => Of(OrmKind.UInt32, v, x => x);

    /// <summary>A <c>UINT64</c>, or NULL.</summary>
    public static OrmParam UInt64(ulong? v) => Of(OrmKind.UInt64, v, x => x);

    /// <summary>A <c>UINT128</c>, or NULL.</summary>
    public static OrmParam UInt128(UInt128? v) => Of(OrmKind.UInt128, v, x => x);

    /// <summary>A <c>UINT256</c>, or NULL.</summary>
    public static OrmParam UInt256(UInt256? v) => v is { } x ? new OrmParam(OrmKind.UInt256, 0, x) : Null;

    /// <summary>A <c>DECIMAL</c>, or NULL: its coefficient and scale.</summary>
    public static OrmParam Decimal(Decimal128? v) =>
        v is { } x ? new OrmParam(OrmKind.Decimal, (UInt128)x.Coefficient, null, x.Scale) : Null;

    /// <summary>A <c>FLOAT16</c>, or NULL: its bits.</summary>
    public static OrmParam Float16(Half? v) => Of(OrmKind.Float16, v, x => BitConverter.HalfToUInt16Bits(x));

    /// <summary>A <c>FLOAT32</c>, or NULL: its bits.</summary>
    public static OrmParam Float32(float? v) => Of(OrmKind.Float32, v, x => BitConverter.SingleToUInt32Bits(x));

    /// <summary>A <c>FLOAT64</c>, or NULL: its bits.</summary>
    public static OrmParam Float64(double? v) => Of(OrmKind.Float64, v, x => BitConverter.DoubleToUInt64Bits(x));

    /// <summary>A <c>FLOAT128</c>, or NULL.</summary>
    public static OrmParam Float128(Float128? v) => Of(OrmKind.Float128, v, x => x.Bits);

    /// <summary>A <c>FLOAT256</c>, or NULL.</summary>
    public static OrmParam Float256(Float256? v) => v is { } x ? new OrmParam(OrmKind.Float256, 0, x) : Null;

    /// <summary>A <c>TEXT</c>, or NULL.</summary>
    public static OrmParam Text(string? v) => v is null ? Null : new OrmParam(OrmKind.Text, 0, v);

    /// <summary>A <c>JSON</c> text, or NULL.</summary>
    public static OrmParam Json(string? v) => v is null ? Null : new OrmParam(OrmKind.Json, 0, v);

    /// <summary>A <c>BINARY</c>, or NULL.</summary>
    public static OrmParam Binary(byte[]? v) => v is null ? Null : new OrmParam(OrmKind.Binary, 0, v);

    /// <summary>A <c>DOCUMENT</c>'s stored bytes, or NULL.</summary>
    public static OrmParam Document(byte[]? v) => v is null ? Null : new OrmParam(OrmKind.Document, 0, v);

    /// <summary>A <c>DATE</c>, or NULL: its day number.</summary>
    public static OrmParam Date(DateOnly? v) => Of(OrmKind.Date, v, x => (UInt128)(Int128)x.DayNumber);

    /// <summary>A <c>TIME</c>, or NULL: its ticks.</summary>
    public static OrmParam Time(TimeOnly? v) => Of(OrmKind.Time, v, x => (UInt128)(Int128)x.Ticks);

    /// <summary>A <c>TIME WITH TIME ZONE</c>, or NULL.</summary>
    public static OrmParam TimeTz(TimeTz? v) =>
        Of(OrmKind.TimeTz, v, x => ((UInt128)(ushort)x.OffsetMinutes << 64) | (ulong)x.Time.Ticks);

    /// <summary>A <c>TIMESTAMP</c>, or NULL: its ticks.</summary>
    public static OrmParam Timestamp(DateTime? v) => Of(OrmKind.Timestamp, v, x => (UInt128)(Int128)x.Ticks);

    /// <summary>A <c>TIMESTAMP WITH TIME ZONE</c>, or NULL: the UTC instant's ticks and the offset in minutes.</summary>
    public static OrmParam TimestampTz(DateTimeOffset? v) =>
        Of(OrmKind.TimestampTz, v, x => ((UInt128)(ushort)(short)x.TotalOffsetMinutes << 64) | (ulong)x.UtcTicks);

    /// <summary>An <c>INTERVAL YEAR TO MONTH</c>, or NULL.</summary>
    public static OrmParam IntervalYm(IntervalYm? v) => Of(OrmKind.IntervalYm, v, x => (UInt128)(Int128)x.Months);

    /// <summary>An <c>INTERVAL DAY TO SECOND</c>, or NULL: its ticks.</summary>
    public static OrmParam IntervalDs(TimeSpan? v) => Of(OrmKind.IntervalDs, v, x => (UInt128)(Int128)x.Ticks);

    /// <summary>A <c>UUID</c>, or NULL.</summary>
    public static OrmParam Uuid(Guid? v) => v is { } x ? new OrmParam(OrmKind.Uuid, 0, x) : Null;

    /// <summary>A <c>HIERARCHY</c>, or NULL.</summary>
    public static OrmParam Hierarchy(Hierarchy? v) => v is { } x ? new OrmParam(OrmKind.Hierarchy, 0, x) : Null;

    /// <summary>A <c>NODE</c>, or NULL.</summary>
    public static OrmParam Node(GraphElement? v) => v is null ? Null : new OrmParam(OrmKind.Node, 0, v);

    /// <summary>An <c>EDGE</c>, or NULL.</summary>
    public static OrmParam Edge(GraphElement? v) => v is null ? Null : new OrmParam(OrmKind.Edge, 0, v);

    /// <summary>The value as its C# type (<see cref="long"/>, <see cref="string"/>, <see cref="Decimal128"/>, …), or
    /// <c>null</c> for NULL; for executors and tests.</summary>
    public object? Value => Kind switch
    {
        0 => null,
        OrmKind.Boolean => _bits != 0,
        OrmKind.Int8 => (sbyte)(Int128)_bits,
        OrmKind.Int16 => (short)(Int128)_bits,
        OrmKind.Int32 => (int)(Int128)_bits,
        OrmKind.Int64 => (long)(Int128)_bits,
        OrmKind.Int128 => (Int128)_bits,
        OrmKind.UInt8 => (byte)_bits,
        OrmKind.UInt16 => (ushort)_bits,
        OrmKind.UInt32 => (uint)_bits,
        OrmKind.UInt64 => (ulong)_bits,
        OrmKind.UInt128 => _bits,
        OrmKind.Decimal => new Decimal128((Int128)_bits, _scale),
        OrmKind.Float16 => BitConverter.UInt16BitsToHalf((ushort)_bits),
        OrmKind.Float32 => BitConverter.UInt32BitsToSingle((uint)_bits),
        OrmKind.Float64 => BitConverter.UInt64BitsToDouble((ulong)_bits),
        OrmKind.Float128 => new Float128(_bits),
        OrmKind.Date => DateOnly.FromDayNumber((int)(Int128)_bits),
        OrmKind.Time => new TimeOnly((long)(Int128)_bits),
        OrmKind.TimeTz => new TimeTz(new TimeOnly((long)(ulong)_bits), (short)(ushort)(_bits >> 64)),
        OrmKind.Timestamp => new DateTime((long)(Int128)_bits, DateTimeKind.Unspecified),
        OrmKind.TimestampTz => TimestampTzValue(),
        OrmKind.IntervalYm => new IntervalYm((int)(Int128)_bits),
        OrmKind.IntervalDs => new TimeSpan((long)(Int128)_bits),
        _ => _ref,
    };

    private DateTimeOffset TimestampTzValue()
    {
        var offset = TimeSpan.FromMinutes((short)(ushort)(_bits >> 64));
        return new DateTimeOffset((long)(ulong)_bits + offset.Ticks, offset);
    }

    /// <summary>Rents an array of <paramref name="count"/> parameters from <see cref="ArrayPool{T}.Shared"/> (decision
    /// 23); <see cref="Query"/> returns it after the call.</summary>
    public static OrmParam[] Rent(int count) => count == 0 ? [] : ArrayPool<OrmParam>.Shared.Rent(count);

    internal static void Return(OrmParam[] rented, int count)
    {
        if (rented.Length == 0)
        {
            return;
        }
        rented.AsSpan(0, count).Clear();
        ArrayPool<OrmParam>.Shared.Return(rented);
    }

    /// <inheritdoc />
    public bool Equals(OrmParam other) => Kind == other.Kind && Equals(Value, other.Value) ||
        Kind == other.Kind && Value is byte[] a && other.Value is byte[] b && a.AsSpan().SequenceEqual(b);

    /// <inheritdoc />
    public override bool Equals(object? obj) => obj is OrmParam p && Equals(p);

    /// <inheritdoc />
    public override int GetHashCode() => HashCode.Combine(Kind, _bits, _scale);

    /// <summary><c>NULL</c>, or the kind and value, the same on every machine: invariant culture, and dates and times
    /// in ISO 8601's round-trip form ("O").</summary>
    public override string ToString() => IsNull ? "NULL" : $"{Kind} {Value switch
    {
        DateOnly or TimeOnly or DateTime or DateTimeOffset => ((IFormattable)Value).ToString("O", CultureInfo.InvariantCulture),
        IFormattable f => f.ToString(null, CultureInfo.InvariantCulture),
        var v => v?.ToString(),
    }}";

    /// <summary>Equality of kind and value.</summary>
    public static bool operator ==(OrmParam left, OrmParam right) => left.Equals(right);

    /// <summary>Inequality of kind or value.</summary>
    public static bool operator !=(OrmParam left, OrmParam right) => !left.Equals(right);
}

/// <summary>What generated query methods call (decision 15): run the text with the rented parameters, return the
/// array, and shape the result.</summary>
public static class Query
{
    /// <summary>A view query: its rows, each batch checked against <typeparamref name="TRow"/>.</summary>
    public static async ValueTask<Rows<TRow>> RowsAsync<TRow>(
        IOrmExecutor exec, string text, OrmParam[] parameters, int count, CancellationToken ct)
        where TRow : IRowKind<TRow>, allows ref struct
    {
        try
        {
            var result = await exec.QueryAsync(text, parameters.AsMemory(0, count), ct).ConfigureAwait(false);
            return Rows<TRow>.From(result);
        }
        finally
        {
            OrmParam.Return(parameters, count);
        }
    }

    /// <summary>A <c>returns t</c> query: every row materialized as a loaded entity; the batches are released.</summary>
    public static async ValueTask<List<TEntity>> EntitiesAsync<TView, TEntity>(
        IOrmExecutor exec, string text, OrmParam[] parameters, int count, CancellationToken ct)
        where TView : IEntityRow<TView, TEntity>, allows ref struct
    {
        using var rows = await RowsAsync<TView>(exec, text, parameters, count, ct).ConfigureAwait(false);
        return Materialize<TView, TEntity>(rows);
    }

    private static List<TEntity> Materialize<TView, TEntity>(Rows<TView> rows)
        where TView : IEntityRow<TView, TEntity>, allows ref struct
    {
        var list = new List<TEntity>(checked((int)rows.RowCount));
        foreach (var batch in rows)
        {
            foreach (var row in batch)
            {
                list.Add(TView.ToEntity(row));
            }
        }
        return list;
    }

    /// <summary>A data change: the rows affected.</summary>
    public static async ValueTask<long> ChangeAsync(
        IOrmExecutor exec, string text, OrmParam[] parameters, int count, CancellationToken ct)
    {
        try
        {
            return await exec.ChangeAsync(text, parameters.AsMemory(0, count), ct).ConfigureAwait(false);
        }
        finally
        {
            OrmParam.Return(parameters, count);
        }
    }
}
