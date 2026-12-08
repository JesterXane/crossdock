using Crossdock.Contracts.Wire;
using Crossdock.Eventing.Wire;
using Crossdock.Infrastructure.Wire;
using Crossdock.Messaging.RequestReply;

namespace Crossdock.Messaging.Tests.RequestReply;

public enum TestPickState
{
    Open = 0,
    Picked = 1,
    Short = 7,
}

/// <summary>A nested record for the codec tests.</summary>
public sealed record TestLine([property: WireField(1)] string Sku, [property: WireField(2)] int Quantity);

/// <summary>A message with every field kind the codec writes (test data).</summary>
public sealed record TestEverything(
    [property: WireField(1)] bool Flag,
    [property: WireField(2)] byte Small,
    [property: WireField(3)] short Short,
    [property: WireField(4)] int Int,
    [property: WireField(5)] long Long,
    [property: WireField(6)] uint Unsigned,
    [property: WireField(7)] double Ratio,
    [property: WireField(8)] decimal Price,
    [property: WireField(9)] string Text,
    [property: WireField(10)] Guid Id,
    [property: WireField(11)] DateTimeOffset At,
    [property: WireField(12)] DateOnly Day,
    [property: WireField(13)] TimeSpan Took,
    [property: WireField(14)] byte[] Blob,
    [property: WireField(15)] TestPickState State,
    [property: WireField(16)] string? Note,
    [property: WireField(17)] int? MaybeCount,
    [property: WireField(18)] IReadOnlyList<TestLine> Lines,
    [property: WireField(19)] TestLine? Extra) : IWireMessage
{
    public static string WireName => "test.everything";

    public static ushort WireVersion => 1;
}

/// <summary>Version 1 of a message that later gained a field.</summary>
public sealed record TestStockV1([property: WireField(1)] string Sku, [property: WireField(2)] int OnHand) : IWireMessage
{
    public static string WireName => "test.stock";

    public static ushort WireVersion => 1;
}

/// <summary>Version 2: a warehouse was added; a version 1 message is read as warehouse "main".</summary>
public sealed record TestStockV2([property: WireField(1)] string Sku, [property: WireField(2)] int OnHand, [property: WireField(3)] string Warehouse) : IWireMessage
{
    public static string WireName => "test.stock";

    public static ushort WireVersion => 2;
}

/// <summary>Version 3, with no upgrade registered from version 2.</summary>
public sealed record TestStockV3([property: WireField(1)] string Sku) : IWireMessage
{
    public static string WireName => "test.stock";

    public static ushort WireVersion => 3;
}

public sealed record TestBadName([property: WireField(1)] int X) : IWireMessage
{
    public static string WireName => "Test.Bad";

    public static ushort WireVersion => 1;
}

public sealed record TestUnsigned64([property: WireField(1)] ulong X) : IWireMessage
{
    public static string WireName => "test.unsigned64";

    public static ushort WireVersion => 1;
}

public sealed record TestDuplicateOrdinal([property: WireField(1)] int X, [property: WireField(1)] int Y) : IWireMessage
{
    public static string WireName => "test.duplicate-ordinal";

    public static ushort WireVersion => 1;
}

/// <summary>A message with a set behind <see cref="IReadOnlyCollection{T}"/> (test data).</summary>
public sealed record TestTags([property: WireField(1)] IReadOnlyCollection<string> Tags) : IWireMessage
{
    public static string WireName => "test.tags";

    public static ushort WireVersion => 1;
}

/// <summary>
/// MSG 8 codec (Crossdock.Infrastructure.Wire, through <see cref="WireMessages"/>): round trips of every field kind, the
/// exact v1 bytes (golden), typed errors for wrong, newer, truncated or trailing bytes, and older versions read through
/// registered upgrades.
/// </summary>
public sealed class WireCodecTests
{
    private static readonly TestEverything Everything = new(
        true, 200, -300, int.MinValue, long.MaxValue, uint.MaxValue, 0.125, -1234.5600m, "café 漢字", Guid.Parse("01938c2e-0000-7000-8000-000000000001"),
        DateTimeOffset.FromUnixTimeMilliseconds(1_796_601_600_123), new DateOnly(2026, 12, 7), TimeSpan.FromMilliseconds(1500.25), [0, 1, 255], TestPickState.Short,
        null, 42, [new TestLine("SKU-1", 3), new TestLine("SKU-2", -1)], new TestLine("SKU-3", 0));

    [Fact]
    public void Every_field_kind_round_trips()
    {
        var bytes = WireMessages.Encode(Everything);
        var decoded = WireMessages.Decode<TestEverything>(bytes).Value;

        Assert.Equal(Everything with { Blob = decoded.Blob, Lines = decoded.Lines }, decoded);
        Assert.Equal(Everything.Blob, decoded.Blob);
        Assert.Equal(Everything.Lines, decoded.Lines);
        Assert.Equal(4, decoded.Price.Scale); // the decimal's scale is kept: -1234.5600, not -1234.56
        Assert.Null(decoded.Note);
    }

    [Fact]
    public void A_request_is_written_in_the_documented_v1_layout()
    {
        // format 1 | name length 16 | "test.price-query" | version 0x0001 | "SKU-1" (length 5) | quantity 3 (zigzag 6)
        byte[] golden = Convert.FromHexString("0110" + "746573742E70726963652D7175657279" + "0001" + "05534B552D31" + "06");
        Assert.Equal(golden, WireMessages.Encode(new PriceQuery("SKU-1", 3)));
        Assert.Equal(new PriceQuery("SKU-1", 3), WireMessages.Decode<PriceQuery>(golden).Value);

        // a decimal is its four 32-bit parts, big-endian: 3.75 = 375 with scale 2 (flags 0x00020000)
        byte[] quote = Convert.FromHexString("0110" + "746573742E70726963652D71756F7465" + "0001" + "05534B552D31"
            + "00000177" + "00000000" + "00000000" + "00020000" + "0161");
        Assert.Equal(quote, WireMessages.Encode(new PriceQuote("SKU-1", 3.75m, "a")));
        Assert.Equal(new PriceQuote("SKU-1", 3.75m, "a"), WireMessages.Decode<PriceQuote>(quote).Value);
    }

    [Theory]
    [InlineData(0L, "00")]
    [InlineData(-1L, "01")]
    [InlineData(1L, "02")]
    [InlineData(63L, "7E")]
    [InlineData(-64L, "7F")]
    [InlineData(64L, "8001")]
    [InlineData(long.MinValue, "FFFFFFFFFFFFFFFFFF01")]
    public void Integers_are_zigzag_LEB128(long value, string hex)
    {
        var writer = new WireWriter();
        writer.WriteVarInt(value);
        Assert.Equal(hex, Convert.ToHexString(writer.ToArray()));
        var reader = new WireReader(writer.ToArray());
        Assert.Equal(value, reader.ReadVarInt());
    }

    [Fact]
    public void Bytes_that_are_not_the_asked_type_or_version_or_are_cut_short_give_a_typed_error()
    {
        var request = WireMessages.Encode(new PriceQuery("SKU-1", 3));
        Assert.Equal(WireErrorCode.WrongType, WireMessages.Decode<PriceQuote>(request).Error.Code);
        Assert.Equal(WireErrorCode.UnknownFormat, WireMessages.Decode<PriceQuery>([2, .. request[1..]]).Error.Code);
        Assert.Equal(WireErrorCode.UnsupportedVersion, WireMessages.Decode<PriceQuery>([.. request[..18], 0, 2, .. request[20..]]).Error.Code); // v2: newer than this code
        Assert.Equal(WireErrorCode.Truncated, WireMessages.Decode<PriceQuery>(request[..^1]).Error.Code);
        Assert.Equal(WireErrorCode.Truncated, WireMessages.Decode<PriceQuery>([]).Error.Code);
        Assert.Equal(WireErrorCode.TrailingBytes, WireMessages.Decode<PriceQuery>([.. request, 0]).Error.Code);

        var everything = WireMessages.Encode(Everything);
        Assert.Equal(WireErrorCode.InvalidValue, WireMessages.Decode<TestEverything>([.. everything[..19], 2, .. everything[20..]]).Error.Code); // a bool of 2
    }

    [Fact]
    public void An_older_version_is_read_through_its_registered_upgrade_and_a_version_with_none_is_refused()
    {
        WireMessages.RegisterUpgrade<TestStockV1, TestStockV2>(v1 => new TestStockV2(v1.Sku, v1.OnHand, "main"));
        var v1 = WireMessages.Encode(new TestStockV1("SKU-1", 12));

        Assert.Equal(new TestStockV2("SKU-1", 12, "main"), WireMessages.Decode<TestStockV2>(v1).Value);
        Assert.Equal(new TestStockV1("SKU-1", 12), WireMessages.Decode<TestStockV1>(v1).Value);
        Assert.Equal(WireErrorCode.UnsupportedVersion, WireMessages.Decode<TestStockV3>(v1).Error.Code); // no upgrade from v2 to v3
        Assert.Equal(WireErrorCode.UnsupportedVersion, WireMessages.Decode<TestStockV1>(WireMessages.Encode(new TestStockV2("SKU-1", 1, "x"))).Error.Code);
    }

    [Fact]
    public void A_type_with_a_bad_name_duplicate_ordinals_or_a_sub_millisecond_time_is_refused()
    {
        Assert.Throws<TypeInitializationException>(() => WireMessages.Encode(new TestBadName(1)));
        Assert.Throws<TypeInitializationException>(() => WireMessages.Encode(new TestDuplicateOrdinal(1, 2)));
        Assert.Throws<TypeInitializationException>(() => WireMessages.Encode(new TestUnsigned64(1))); // no encoding for a ulong
        Assert.Throws<ArgumentException>(() => WireMessages.Encode(Everything with { At = Everything.At.AddTicks(1) }));
        Assert.Throws<ArgumentException>(() => WireMessages.Encode(Everything with { Text = null! }));
        Assert.Throws<ArgumentException>(() => WireMessages.Encode(Everything with { State = (TestPickState)3 }));
        Assert.Equal("A wire name cannot be empty.", WireSchema.NameProblem(""));
        Assert.NotNull(WireSchema.NameProblem("a..b"));
        Assert.NotNull(WireSchema.NameProblem("a."));
        Assert.NotNull(WireSchema.NameProblem(new string('a', 129)));
        Assert.Null(WireSchema.NameProblem("crossdock.orders.price-query"));
    }

    [Fact]
    public void A_schema_lists_its_fields_in_ordinal_order()
    {
        var schema = WireMessages.SchemaOf<TestEverything>();
        Assert.Equal(("test.everything", (ushort)1), (schema.Name, schema.Version));
        Assert.Equal(Enumerable.Range(1, 19), schema.Fields.Select(f => f.Ordinal));
    }

    // format 1 | "test.price-query" | version 1 | "SKU-1", then the quantity's bytes
    private const string QueryPrefix = "0110" + "746573742E70726963652D7175657279" + "0001" + "05534B552D31";

    [Theory]
    [InlineData("8600")] // 3 (zigzag 6) with a trailing zero group: two encodings of one value
    [InlineData("868000")]
    public void A_varint_not_in_its_shortest_form_is_refused(string quantity)
    {
        Assert.Equal(new PriceQuery("SKU-1", 3), WireMessages.Decode<PriceQuery>(Convert.FromHexString(QueryPrefix + "06")).Value);
        var error = WireMessages.Decode<PriceQuery>(Convert.FromHexString(QueryPrefix + quantity)).Error;
        Assert.Equal(WireErrorCode.InvalidValue, error.Code);
        Assert.Contains("shortest form", error.Message);
    }

    [Fact]
    public void A_varint_longer_than_64_bits_is_refused()
    {
        var error = WireMessages.Decode<PriceQuery>(Convert.FromHexString(QueryPrefix + "FFFFFFFFFFFFFFFFFF7F")).Error;
        Assert.Equal(WireErrorCode.InvalidValue, error.Code);
        Assert.Contains("longer than 64 bits", error.Message);
    }

    [Fact]
    public void A_string_that_is_not_valid_utf8_is_refused()
    {
        // "SKU-1" replaced by C3 28: a 2-byte lead followed by a byte that cannot continue it
        var bytes = Convert.FromHexString("0110" + "746573742E70726963652D7175657279" + "0001" + "02C328" + "06");
        var error = WireMessages.Decode<PriceQuery>(bytes).Error;
        Assert.Equal(WireErrorCode.InvalidValue, error.Code);
        Assert.Contains("UTF-8", error.Message);
    }

    [Fact]
    public void A_set_behind_IReadOnlyCollection_is_written_item_by_item_and_read_back_as_a_list()
    {
        var tags = new TestTags(new HashSet<string>(StringComparer.Ordinal) { "fragile", "cold" });
        var bytes = WireMessages.Encode(tags);
        var decoded = WireMessages.Decode<TestTags>(bytes).Value;
        Assert.Equal(tags.Tags.Order(StringComparer.Ordinal), decoded.Tags.Order(StringComparer.Ordinal));
        Assert.IsType<List<string>>(decoded.Tags);
        Assert.Equal(2, bytes[^14]); // the count, then "fragile" and "cold" (or the other way round), each with its length
    }

    [Fact]
    public void Layouts_of_many_types_can_be_built_at_the_same_time()
    {
        // NullabilityInfoContext is not thread-safe; each build has its own. Not deterministic: a shared context fails
        // here only when two builds happen to collide.
        Type[] types = [typeof(TestEverything), typeof(TestStockV1), typeof(TestStockV2), typeof(TestLine), typeof(TestTags), typeof(PriceQuery), typeof(PriceQuote)];
        for (var round = 0; round < 50; round++)
        {
            Parallel.For(0, types.Length * 8, i =>
            {
                var type = types[i % types.Length];
                var schema = WireSchema.Build("test.parallel-" + (i % types.Length).ToString(System.Globalization.CultureInfo.InvariantCulture), 1, type, WireMessages.FieldsOf);
                Assert.NotNull(schema);
            });
        }
    }
}
