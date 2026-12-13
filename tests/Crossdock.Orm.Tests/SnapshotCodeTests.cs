using Crossdock.Orm;
using Crossdock.Orm.Snapshots.Types;

namespace Crossdock.Orm.Tests;

// The generator's C# snapshot of `types.cxs` (one column of every kind), run on the in-memory executor.
public sealed class SnapshotCodeTests
{
    private static readonly Guid Id = Guid.Parse("00112233-4455-6677-8899-aabbccddeeff");

    private static object Sample(OrmKind kind) => kind switch
    {
        OrmKind.Boolean => true,
        OrmKind.Int8 => (sbyte)-8,
        OrmKind.Int16 => (short)-16,
        OrmKind.Int32 => -32,
        OrmKind.Int64 => -64L,
        OrmKind.Int128 => (Int128)(-128),
        OrmKind.Int256 => new Int256(1, 2, 3, 4),
        OrmKind.UInt8 => (byte)8,
        OrmKind.UInt16 => (ushort)16,
        OrmKind.UInt32 => 32u,
        OrmKind.UInt64 => 64ul,
        OrmKind.UInt128 => (UInt128)128,
        OrmKind.UInt256 => new UInt256(4, 3, 2, 1),
        OrmKind.Float16 => (Half)0.5,
        OrmKind.Float32 => 1.5f,
        OrmKind.Float64 => 2.5,
        OrmKind.Float128 => new Float128(99),
        OrmKind.Float256 => new Float256(1, 2),
        OrmKind.Text => "a caption",
        OrmKind.Binary => new byte[] { 1, 2, 3 },
        OrmKind.Date => new DateOnly(2026, 12, 12),
        OrmKind.Time => new TimeOnly(12, 30),
        OrmKind.TimeTz => new TimeTz(new TimeOnly(8, 0), 60),
        OrmKind.Timestamp => new DateTime(2026, 12, 12, 9, 0, 0),
        OrmKind.TimestampTz => new DateTimeOffset(2026, 12, 12, 9, 0, 0, TimeSpan.FromHours(2)),
        OrmKind.IntervalYm => new IntervalYm(13),
        OrmKind.IntervalDs => TimeSpan.FromMinutes(90),
        OrmKind.Uuid => Id,
        OrmKind.Json => "{\"k\":1}",
        OrmKind.Document => new byte[] { 9 },
        OrmKind.Hierarchy => new Hierarchy([1, 2]),
        _ => throw new ArgumentOutOfRangeException(nameof(kind)),
    };

    /// <summary>A batch of the sample table's columns: one row with every value, and a NULL remark and price.</summary>
    private static MemBatchBuilder SampleRows()
    {
        var kinds = SampleView.Columns.ToArray();
        var b = new MemBatchBuilder([.. kinds.Select((k, i) => ($"c{i}", k))]);
        var row = kinds.Select(k => k.Kind == OrmKind.Decimal ? new Decimal128(1234, k.Scale) : (object?)Sample(k.Kind))
            .ToArray();
        row[(int)SampleColumn.Remark] = null;
        row[(int)SampleColumn.UnitPrice] = null;
        return b.Row(row);
    }

    [Fact]
    public async Task An_entity_query_loads_every_kind()
    {
        var exec = new MemExecutor().Answer(KindsQueries.SampleByIdText, SampleRows());
        var rows = await KindsQueries.SampleByIdAsync(exec, Id);
        var s = Assert.Single(rows);
        Assert.Equal(EntityState.Loaded, s.State);
        Assert.Equal(Id, s.Id);
        Assert.True(s.Active);
        Assert.Equal(-128, s.I128v);
        Assert.Equal(new Decimal128(1234, 2), s.Total);
        Assert.Equal("a caption", s.Caption);
        Assert.Equal(new byte[] { 1, 2, 3 }, s.RawData);
        Assert.Equal(new Hierarchy([1, 2]), s.TreePath);
        Assert.True(s.StampTz.EqualsExact(new DateTimeOffset(2026, 12, 12, 9, 0, 0, TimeSpan.FromHours(2))));
        Assert.Equal("{\"k\":1}", s.JsonBody);
        Assert.Null(s.Remark);
        Assert.Null(s.UnitPrice);
        Assert.Equal(OrmParam.Uuid(Id), Assert.Single(exec.Calls).Parameters[0]);
    }

    [Fact]
    public async Task Setters_track_changes_on_loaded_rows_only()
    {
        var exec = new MemExecutor().Answer(KindsQueries.SampleByIdText, SampleRows());
        var s = (await KindsQueries.SampleByIdAsync(exec, Id))[0];
        Assert.Empty(s.Changed());
        s.Caption = "renamed";
        s.Remark = "now set";
        Assert.True(s.IsChanged(SampleColumn.Caption));
        Assert.False(s.IsChanged(SampleColumn.Active));
        Assert.Equal([SampleColumn.Caption, SampleColumn.Remark], s.Changed());
        Assert.Equal("a caption", s.OriginalCaption.Value);
        Assert.True(s.OriginalRemark.HasValue);
        Assert.Null(s.OriginalRemark.Value);
        s.Caption = "a caption";
        s.Remark = null;
        Assert.Empty(s.Changed());
        Assert.False(s.OriginalCaption.HasValue);

        var fresh = new Sample(Id, true, 0, 0, 0, 0, 0, default, 0, 0, 0, 0, 0, default, new Decimal128(0, 2), default,
            0, 0, default, default, "", [], default, default, default, default, default, default, default, default,
            "{}", [], null, null);
        fresh.Caption = "x";
        Assert.Equal(EntityState.New, fresh.State);
        Assert.Empty(fresh.Changed());
    }

    [Fact]
    public async Task A_view_query_reads_rows_in_place_and_shows_null()
    {
        var b = new MemBatchBuilder([.. SampleSummaryRow.Columns.ToArray().Select((k, i) => ($"c{i}", k))])
            .Row("one", "a remark", new Decimal128(5, 2), new DateTimeOffset(2026, 1, 1, 0, 0, 0, TimeSpan.Zero))
            .Row("two", null, new Decimal128(6, 2), new DateTimeOffset(2026, 1, 2, 0, 0, 0, TimeSpan.Zero));
        var exec = new MemExecutor().Answer(KindsQueries.SampleSummaryText, b);
        using var rows = await KindsQueries.SampleSummaryAsync(exec, Id);
        var seen = new List<(string, string?, bool)>();
        foreach (var batch in rows)
        {
            foreach (var row in batch)
            {
                seen.Add((row.CaptionString(), row.RemarkString(), row.RemarkIsNull));
                Assert.Equal(row.RemarkIsNull, row.Remark.IsEmpty);
            }
        }
        Assert.Equal([("one", "a remark", false), ("two", null, true)], seen);
    }

    [Fact]
    public async Task Views_of_an_entity_query_read_without_materializing()
    {
        var exec = new MemExecutor().Answer(KindsQueries.SampleByIdText, SampleRows());
        using var rows = await KindsQueries.SampleByIdViewsAsync(exec, Id);
        var view = rows[0][0];
        Assert.Equal("a caption"u8.ToArray(), view.Caption.ToArray());
        Assert.Equal(new Hierarchy([1, 2]), view.TreePath);
        Assert.Equal(new byte[] { 0x81, 0x01, 0x81, 0x02 }, view.TreePathBytes.ToArray());
        Assert.True(view.RemarkIsNull);
        Assert.Null(view.UnitPrice);
    }

    [Fact]
    public async Task A_change_binds_its_parameters_in_order()
    {
        var exec = new MemExecutor().AnswerChange(KindsQueries.SetManyText, 1);
        var n = await KindsQueries.SetManyAsync(exec, Id, true, "c", [7], new DateOnly(2026, 1, 1),
            new Decimal128(100, 2), "{}", null, new Decimal128(5, 3));
        Assert.Equal(1, n);
        var p = Assert.Single(exec.Calls).Parameters;
        Assert.Equal(9, p.Length);
        Assert.Equal(OrmParam.Text("c"), p[2]);
        Assert.Equal(OrmParam.Binary([7]), p[3]);
        Assert.True(p[7].IsNull);
        Assert.Equal(new Decimal128(5, 3), p[8].Value);
    }

    [Fact]
    public void Handles_name_their_table_and_columns()
    {
        Assert.Equal("sample", SampleTable.Table.Name);
        Assert.Equal("sample.unit_price", SampleTable.UnitPrice.Qualified);
        Assert.True(SampleTable.UnitPrice.Nullable);
        Assert.Equal(new ColumnKind(OrmKind.Decimal, 9, 3), SampleTable.UnitPrice.Kind);
        Assert.Equal((int)SampleColumn.Caption, SampleTable.Caption.Index);
    }
}
