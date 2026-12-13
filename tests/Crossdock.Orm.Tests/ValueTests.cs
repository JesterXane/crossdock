using Crossdock.Orm;

namespace Crossdock.Orm.Tests;

public sealed class ValueTests
{
    [Theory]
    [InlineData("19.99", 2, 1999)]
    [InlineData("-0.5", 3, -500)]
    [InlineData("7", 0, 7)]
    [InlineData("1.200", 1, 12)]
    public void Decimal128_from_decimal_is_exact(string value, byte scale, long coefficient)
    {
        var d = Decimal128.FromDecimal(decimal.Parse(value, System.Globalization.CultureInfo.InvariantCulture), scale);
        Assert.Equal(coefficient, d.Coefficient);
        Assert.Equal(scale, d.Scale);
    }

    [Fact]
    public void Decimal128_refuses_lost_digits()
    {
        Assert.Throws<ArgumentException>(() => Decimal128.FromDecimal(1.234m, 2));
    }

    [Fact]
    public void Decimal128_to_decimal_overflows_past_96_bits()
    {
        Assert.Equal(-12.34m, new Decimal128(-1234, 2).ToDecimal());
        Assert.Throws<OverflowException>(() => new Decimal128(Int128.One << 100, 0).ToDecimal());
        Assert.Throws<OverflowException>(() => new Decimal128(1, 30).ToDecimal());
    }

    [Fact]
    public void Decimal128_prints_its_scale()
    {
        Assert.Equal("0.05", new Decimal128(5, 2).ToString());
        Assert.Equal("-1.0", new Decimal128(-10, 1).ToString());
        Assert.NotEqual(new Decimal128(10, 1), new Decimal128(100, 2));
    }

    [Fact]
    public void Hierarchy_decodes_ord_int_codes()
    {
        Assert.Equal(new Hierarchy([0, 1, -1, 256]), Hierarchy.Decode([0x80, 0x81, 0x01, 0x7F, 0x82, 0x01, 0x00]));
        Assert.Equal("/0/1/-1/256/", new Hierarchy([0, 1, -1, 256]).ToString());
        Assert.Equal(new Hierarchy([-256]), Hierarchy.Decode([0x7E, 0x00]));
    }

    [Theory]
    [InlineData(new byte[] { 0x81, 0x00 })]
    [InlineData(new byte[] { 0x7E, 0xFF })]
    [InlineData(new byte[] { 0x82, 0x01 })]
    [InlineData(new byte[] { 0x90 })]
    [InlineData(new byte[] { 0x88, 0x80, 0, 0, 0, 0, 0, 0, 0 })]
    public void Hierarchy_refuses_bad_codes(byte[] bytes)
    {
        Assert.Throws<FormatException>(() => Hierarchy.Decode(bytes));
    }

    [Fact]
    public void Same_compares_floats_bitwise_and_offsets_exactly()
    {
        Assert.True(Same.Equal(double.NaN, double.NaN));
        Assert.False(Same.Equal(0.0, -0.0));
        Assert.True(Same.Equal<float?>(null, null));
        Assert.False(Same.Equal<double?>(0.0, -0.0));
        var at = new DateTimeOffset(2026, 1, 1, 0, 0, 0, TimeSpan.Zero);
        Assert.False(Same.Equal(at, at.ToOffset(TimeSpan.FromHours(1))));
        Assert.False(Same.Equal(new DateTime(1, DateTimeKind.Utc), new DateTime(1, DateTimeKind.Local)));
        Assert.True(Same.Equal(new byte[] { 1, 2 }, new byte[] { 1, 2 }));
        Assert.False(Same.Equal("a", "A"));
    }

    [Fact]
    public void Setting_a_loaded_value_back_clears_its_dirty_bit()
    {
        var exec = new MemExecutor();
        var item = new Item(1, "bolt");
        item.Name = "nut";
        Assert.False(item.IsChanged);

        var loaded = LoadedItem();
        loaded.Name = "bolt";
        Assert.False(loaded.IsChanged);
        loaded.Name = "nut";
        Assert.True(loaded.IsChanged);
        Assert.Equal([1], loaded.Changed());
        Assert.Equal("bolt", loaded.OriginalName.Value);
        loaded.Name = "washer";
        Assert.Equal("bolt", loaded.OriginalName.Value);
        loaded.Name = "bolt";
        Assert.False(loaded.IsChanged);
        Assert.False(loaded.OriginalName.HasValue);
        Assert.Empty(exec.Calls);
    }

    [Fact]
    public void Track_bits_lists_every_set_bit()
    {
        var list = new List<int>();
        Track.Bits(0b1010_0001UL | (1UL << 63), 64, list);
        Assert.Equal([64, 69, 71, 127], list);
    }

    [Fact]
    public void Parameters_keep_kind_and_value()
    {
        Assert.True(OrmParam.Int32(null).IsNull);
        Assert.Equal(OrmParam.Null, OrmParam.Text(null));
        Assert.Equal(-5, OrmParam.Int32(-5).Value);
        Assert.Equal(-5L, OrmParam.Int64(-5).Value);
        Assert.Equal(OrmKind.Decimal, OrmParam.Decimal(new Decimal128(5, 2)).Kind);
        Assert.Equal(new Decimal128(5, 2), OrmParam.Decimal(new Decimal128(5, 2)).Value);
        Assert.Equal(double.NaN, OrmParam.Float64(double.NaN).Value);
        Assert.Equal(new DateOnly(2026, 12, 12), OrmParam.Date(new DateOnly(2026, 12, 12)).Value);
        var at = new DateTimeOffset(2026, 1, 1, 0, 0, 0, TimeSpan.FromMinutes(-150));
        Assert.True(((DateTimeOffset)OrmParam.TimestampTz(at).Value!).EqualsExact(at));
        Assert.Equal(new TimeTz(new TimeOnly(1, 2), 30), OrmParam.TimeTz(new TimeTz(new TimeOnly(1, 2), 30)).Value);
        Assert.NotEqual(OrmParam.Int32(1), OrmParam.Int64(1));
        Assert.Equal(OrmParam.Binary([1, 2]), OrmParam.Binary([1, 2]));
    }

    [Fact]
    public void Parameters_print_the_same_in_every_culture()
    {
        var saved = System.Globalization.CultureInfo.CurrentCulture;
        try
        {
            System.Globalization.CultureInfo.CurrentCulture = new System.Globalization.CultureInfo("de-DE");
            Assert.Equal("Date 2026-01-02", OrmParam.Date(new DateOnly(2026, 1, 2)).ToString());
            Assert.Equal("Float64 1.5", OrmParam.Float64(1.5).ToString());
            Assert.Equal("Text a", OrmParam.Text("a").ToString());
            Assert.Equal("NULL", OrmParam.Null.ToString());
        }
        finally
        {
            System.Globalization.CultureInfo.CurrentCulture = saved;
        }
    }

    private static Item LoadedItem()
    {
        using var batch = new MemBatchBuilder(
                ("id", new ColumnKind(OrmKind.Int64)),
                ("name", new ColumnKind(OrmKind.Text)),
                ("price", new ColumnKind(OrmKind.Decimal, 12, 2)),
                ("listed", new ColumnKind(OrmKind.Date)))
            .Row(1L, "bolt", null, new DateOnly(2026, 1, 1))
            .Build();
        return Item.FromView(ItemView.Create(new BatchReader(batch), 0));
    }
}
