using System.Text;
using Crossdock.Orm;

namespace Crossdock.Orm.Tests;

public sealed class BatchTests
{
    [Fact]
    public void Every_fixed_kind_round_trips_through_the_C_ABI_layout()
    {
        var at = new DateTimeOffset(2026, 12, 12, 9, 30, 0, TimeSpan.FromMinutes(-300));
        var guid = Guid.Parse("01234567-89ab-cdef-0123-456789abcdef");
        var cases = new (OrmKind Kind, object Value)[]
        {
            (OrmKind.Boolean, true),
            (OrmKind.Int8, (sbyte)-5),
            (OrmKind.Int16, (short)-300),
            (OrmKind.Int32, -70000),
            (OrmKind.Int64, long.MinValue),
            (OrmKind.Int128, Int128.MinValue),
            (OrmKind.Int256, new Int256(1, 2, 3, ulong.MaxValue)),
            (OrmKind.UInt8, (byte)200),
            (OrmKind.UInt16, (ushort)60000),
            (OrmKind.UInt32, uint.MaxValue),
            (OrmKind.UInt64, ulong.MaxValue),
            (OrmKind.UInt128, UInt128.MaxValue),
            (OrmKind.UInt256, new UInt256(4, 3, 2, 1)),
            (OrmKind.Float16, (Half)1.5),
            (OrmKind.Float32, 2.25f),
            (OrmKind.Float64, -3.125),
            (OrmKind.Float128, new Float128(UInt128.MaxValue - 7)),
            (OrmKind.Float256, new Float256(5, 6)),
            (OrmKind.Date, new DateOnly(2026, 12, 12)),
            (OrmKind.Time, new TimeOnly(23, 59, 58, 999)),
            (OrmKind.TimeTz, new TimeTz(new TimeOnly(8, 0), -90)),
            (OrmKind.Timestamp, new DateTime(2026, 1, 2, 3, 4, 5)),
            (OrmKind.TimestampTz, at),
            (OrmKind.IntervalYm, new IntervalYm(-14)),
            (OrmKind.IntervalDs, TimeSpan.FromMilliseconds(-1234.5)),
            (OrmKind.Uuid, guid),
        };
        foreach (var (kind, value) in cases)
        {
            using var batch = new MemBatchBuilder(("v", new ColumnKind(kind))).Row(value).Row([null]).Build();
            BatchShape.Check(batch, [new ColumnKind(kind)]);
            var r = new BatchReader(batch);
            Assert.False(r.IsNull(0, 0));
            Assert.True(r.IsNull(0, 1));
            object read = kind switch
            {
                OrmKind.Boolean => r.Boolean(0, 0),
                OrmKind.Int8 => r.Int8(0, 0),
                OrmKind.Int16 => r.Int16(0, 0),
                OrmKind.Int32 => r.Int32(0, 0),
                OrmKind.Int64 => r.Int64(0, 0),
                OrmKind.Int128 => r.Int128(0, 0),
                OrmKind.Int256 => r.Int256(0, 0),
                OrmKind.UInt8 => r.UInt8(0, 0),
                OrmKind.UInt16 => r.UInt16(0, 0),
                OrmKind.UInt32 => r.UInt32(0, 0),
                OrmKind.UInt64 => r.UInt64(0, 0),
                OrmKind.UInt128 => r.UInt128(0, 0),
                OrmKind.UInt256 => r.UInt256(0, 0),
                OrmKind.Float16 => r.Float16(0, 0),
                OrmKind.Float32 => r.Float32(0, 0),
                OrmKind.Float64 => r.Float64(0, 0),
                OrmKind.Float128 => r.Float128(0, 0),
                OrmKind.Float256 => r.Float256(0, 0),
                OrmKind.Date => r.Date(0, 0),
                OrmKind.Time => r.Time(0, 0),
                OrmKind.TimeTz => r.TimeTz(0, 0),
                OrmKind.Timestamp => r.Timestamp(0, 0),
                OrmKind.TimestampTz => r.TimestampTz(0, 0),
                OrmKind.IntervalYm => r.IntervalYm(0, 0),
                OrmKind.IntervalDs => r.IntervalDs(0, 0),
                OrmKind.Uuid => r.Uuid(0, 0),
                _ => throw new InvalidOperationException(),
            };
            Assert.Equal(value, read);
        }
    }

    [Fact]
    public void A_timestamp_with_time_zone_keeps_its_offset()
    {
        var at = new DateTimeOffset(2026, 12, 12, 9, 30, 0, TimeSpan.FromMinutes(330));
        using var batch = new MemBatchBuilder(("v", new ColumnKind(OrmKind.TimestampTz))).Row(at).Build();
        var read = new BatchReader(batch).TimestampTz(0, 0);
        Assert.True(read.EqualsExact(at));
    }

    [Fact]
    public void A_uuid_is_stored_big_endian()
    {
        var guid = Guid.Parse("01234567-89ab-cdef-0123-456789abcdef");
        using var batch = new MemBatchBuilder(("v", new ColumnKind(OrmKind.Uuid))).Row(guid).Build();
        unsafe
        {
            var data = new ReadOnlySpan<byte>(batch.DataOf(0), 16);
            Assert.Equal("0123456789ABCDEF0123456789ABCDEF", Convert.ToHexString(data));
        }
    }

    [Fact]
    public void Decimals_read_at_the_column_scale()
    {
        var kind = new ColumnKind(OrmKind.Decimal, 12, 2);
        using var batch = new MemBatchBuilder(("p", kind)).Row(Decimal128.FromDecimal(19.99m, 2)).Build();
        BatchShape.Check(batch, [kind]);
        var read = new BatchReader(batch).Decimal(0, 0, 2);
        Assert.Equal(1999, read.Coefficient);
        Assert.Equal(19.99m, read.ToDecimal());
    }

    [Fact]
    public void Variable_kinds_read_their_bytes()
    {
        var hierarchy = new Hierarchy([1, -1, 0, 300, long.MinValue, long.MaxValue]);
        using var batch = new MemBatchBuilder(
                ("t", new ColumnKind(OrmKind.Text)),
                ("b", new ColumnKind(OrmKind.Binary)),
                ("j", new ColumnKind(OrmKind.Json)),
                ("h", new ColumnKind(OrmKind.Hierarchy)))
            .Row("héllo", new byte[] { 1, 2, 3 }, "{\"a\":1}", hierarchy)
            .Row("", Array.Empty<byte>(), null, null)
            .Build();
        BatchShape.Check(batch, [new(OrmKind.Text), new(OrmKind.Binary), new(OrmKind.Json), new(OrmKind.Hierarchy)]);
        var r = new BatchReader(batch);
        Assert.Equal("héllo", r.String(0, 0));
        Assert.Equal("héllo"u8.ToArray(), r.Bytes(0, 0).ToArray());
        Assert.Equal(new byte[] { 1, 2, 3 }, r.Bytes(1, 0).ToArray());
        Assert.Equal("{\"a\":1}", r.String(2, 0));
        Assert.Equal(hierarchy, r.Hierarchy(3, 0));
        Assert.Equal("", r.String(0, 1));
        Assert.False(r.IsNull(1, 1));
        Assert.True(r.IsNull(2, 1));
    }

    [Fact]
    public void Graph_elements_read_from_the_element_table()
    {
        var a = new GraphElement(7, 2, [9, 9]);
        var b = new GraphElement(7, 3, [1]);
        using var batch = new MemBatchBuilder(("n", new ColumnKind(OrmKind.Node)), ("e", new ColumnKind(OrmKind.Edge)))
            .Row(a, b)
            .Row(b, null)
            .Build();
        BatchShape.Check(batch, [new(OrmKind.Node), new(OrmKind.Edge)]);
        var r = new BatchReader(batch);
        Assert.Equal(a, r.Element(0, 0).ToElement());
        Assert.Equal(b, r.Element(1, 0).ToElement());
        Assert.Equal(b, r.Element(0, 1).ToElement());
        Assert.True(r.IsNull(1, 1));
    }

    [Fact]
    public void Reads_after_release_throw()
    {
        var batch = new MemBatchBuilder(("v", new ColumnKind(OrmKind.Int32))).Row(1).Build();
        batch.Dispose();
        Assert.True(batch.Released);
        Assert.Throws<ObjectDisposedException>(() => new BatchReader(batch).Int32(0, 0));
        batch.Dispose();
    }

    [Fact]
    public void Shape_check_refuses_a_wrong_column_count()
    {
        using var batch = new MemBatchBuilder(("v", new ColumnKind(OrmKind.Int32))).Row(1).Build();
        var e = Assert.Throws<OrmShapeException>(() => BatchShape.Check(batch, [new(OrmKind.Int32), new(OrmKind.Text)]));
        Assert.Contains("1 columns", e.Message);
    }

    [Fact]
    public void Shape_check_refuses_a_wrong_type()
    {
        using var batch = new MemBatchBuilder(("v", new ColumnKind(OrmKind.Int32))).Row(1).Build();
        var e = Assert.Throws<OrmShapeException>(() => BatchShape.Check(batch, [new(OrmKind.UInt32)]));
        Assert.Contains("type code 0x04", e.Message);
    }

    [Fact]
    public void Shape_check_refuses_a_wrong_decimal_descriptor()
    {
        using var batch = new MemBatchBuilder(("v", new ColumnKind(OrmKind.Decimal, 12, 2)))
            .Row(new Decimal128(1, 2)).Build();
        var e = Assert.Throws<OrmShapeException>(() => BatchShape.Check(batch, [new(OrmKind.Decimal, 12, 3)]));
        Assert.Contains("descriptor 0E0C02", e.Message);
    }

    [Fact]
    public void Shape_check_refuses_text_that_is_not_UTF8()
    {
        using var batch = new MemBatchBuilder(("v", new ColumnKind(OrmKind.Text))).Row(new byte[] { 0xC3, 0x28 }).Build();
        var e = Assert.Throws<OrmShapeException>(() => BatchShape.Check(batch, [new(OrmKind.Text)]));
        Assert.Contains("not valid UTF-8", e.Message);
    }

    [Fact]
    public unsafe void Shape_check_refuses_decreasing_offsets()
    {
        using var batch = new MemBatchBuilder(("v", new ColumnKind(OrmKind.Binary)))
            .Row(new byte[] { 1, 2 }).Row(new byte[] { 3 }).Build();
        batch.OffsetsOf(0)[1] = 1;
        var e = Assert.Throws<OrmShapeException>(() => BatchShape.Check(batch, [new(OrmKind.Binary)]));
        Assert.Contains("offset 1 of row 1", e.Message);
    }

    [Fact]
    public unsafe void Shape_check_refuses_an_element_index_past_the_table()
    {
        using var batch = new MemBatchBuilder(("v", new ColumnKind(OrmKind.Node)))
            .Row(new GraphElement(1, 1, [1])).Build();
        ((uint*)batch.DataOf(0))[0] = 5;
        var e = Assert.Throws<OrmShapeException>(() => BatchShape.Check(batch, [new(OrmKind.Node)]));
        Assert.Contains("names element 5 of 1", e.Message);
    }

    [Fact]
    public void Column_kinds_have_the_DB23_widths_and_layouts()
    {
        Assert.Equal(16, new ColumnKind(OrmKind.Decimal, 38, 0).Width);
        Assert.Equal(32, new ColumnKind(OrmKind.Float256).Width);
        Assert.Equal(16, new ColumnKind(OrmKind.TimestampTz).Width);
        Assert.Equal(4, new ColumnKind(OrmKind.Node).Width);
        Assert.Equal(2, new ColumnKind(OrmKind.Hierarchy).Layout);
        Assert.Equal(3, new ColumnKind(OrmKind.Edge).Layout);
        Assert.Equal("DECIMAL(12, 2)", new ColumnKind(OrmKind.Decimal, 12, 2).ToString());
        Assert.Equal(Encoding.ASCII.GetBytes("\u000e\u000c\u0002"), new ColumnKind(OrmKind.Decimal, 12, 2).Descriptor());
    }
}
