using System.Buffers.Binary;
using System.Globalization;
using System.Numerics;
using Crossdock.Infrastructure.Types;

namespace Crossdock.Tests.Types;

/// <summary>
/// Checks the .NET value types against CrossDB's Rust golden vectors (DB 23): the canonical text of every scalar written
/// by <c>crossdb-types</c> parses in .NET and formats back to the same text, and the fixed-width slots of each
/// <c>row-record/1</c> vector decode to the same values. The file format is documented at the top of
/// <c>crossdb/crates/crossdb-types/src/vectors.rs</c>; the record layout is wiki CrossDB-Storage-Format, "row-record/1".
/// </summary>
public class CrossDbVectorTests
{
    private const string RecordFile = "crossdb/crates/crossdb-types/golden/row-record/v1/rows.txt";
    private const string KeyFile = "crossdb/crates/crossdb-types/golden/row-key/v1/keys.txt";

    /// <summary>The types this test covers; the vector files must hold at least one non-NULL scalar of each.</summary>
    private static readonly string[] CoveredTypes =
    [
        "DECIMAL", "INT8", "INT16", "INT32", "INT64", "INT128", "INT256", "UINT8", "UINT16", "UINT32", "UINT64", "UINT128",
        "UINT256", "FLOAT128", "FLOAT256", "TIME WITH TIME ZONE", "INTERVAL YEAR TO MONTH", "HIERARCHY", "UUID",
    ];

    /// <summary>The fixed-width types the record test decodes (HIERARCHY is variable-width).</summary>
    private static readonly string[] DecodedTypes = CoveredTypes.Where(t => t != "HIERARCHY").ToArray();

    private sealed record Column(string Type, string Element, int Line);

    private sealed record Block(string File, string Kind, string Name, IReadOnlyList<Column> Columns, byte[] Bytes);

    private static readonly Lazy<IReadOnlyList<Block>> Blocks = new(() => [.. ReadBlocks(RecordFile), .. ReadBlocks(KeyFile)]);

    private static string RepositoryRoot()
    {
        for (DirectoryInfo? dir = new(AppContext.BaseDirectory); dir is not null; dir = dir.Parent)
        {
            if (File.Exists(Path.Combine(dir.FullName, "Crossdock.slnx")))
            {
                return dir.FullName;
            }
        }

        throw new InvalidOperationException("Crossdock.slnx not found above " + AppContext.BaseDirectory);
    }

    private static IEnumerable<Block> ReadBlocks(string relativePath)
    {
        string[] lines = File.ReadAllLines(Path.Combine(RepositoryRoot(), relativePath));
        string fileName = Path.GetFileName(relativePath);
        string? kind = null;
        string name = string.Empty;
        var columns = new List<Column>();
        for (int i = 0; i < lines.Length; i++)
        {
            string line = lines[i];
            if (line.StartsWith('#') || line.Length == 0)
            {
                continue;
            }

            if (line.StartsWith("row ", StringComparison.Ordinal) || line.StartsWith("key ", StringComparison.Ordinal))
            {
                kind = line[..3];
                name = line[4..];
                columns = [];
            }
            else if (line.StartsWith("column ", StringComparison.Ordinal))
            {
                int bar = line.IndexOf(" | ", StringComparison.Ordinal);
                string type = line[7..bar];
                if (kind == "key")
                {
                    // <ASC|DESC> <NULLS FIRST|NULLS LAST> <type>
                    string[] words = type.Split(' ', 4);
                    Assert.True(words.Length == 4 && words[0] is "ASC" or "DESC" && words[1] == "NULLS" && words[2] is "FIRST" or "LAST", $"{fileName}:{i + 1}");
                    type = words[3];
                }

                columns.Add(new Column(type, line[(bar + 3)..], i + 1));
            }
            else if (line.StartsWith("bytes ", StringComparison.Ordinal))
            {
                Assert.NotNull(kind);
                yield return new Block(fileName, kind!, name, columns, Convert.FromHexString(line[6..]));
                kind = null;
            }
            else if (!line.StartsWith("schema-version ", StringComparison.Ordinal))
            {
                Assert.Fail($"{fileName}:{i + 1}: unexpected line '{line}'");
            }
        }
    }

    /// <summary>The covered type a column's type names, or null; <c>DECIMAL(p, s)</c> maps to <c>DECIMAL</c>.</summary>
    private static string? CoveredType(string type)
    {
        string baseType = type.StartsWith("DECIMAL(", StringComparison.Ordinal) ? "DECIMAL" : type;
        return CoveredTypes.Contains(baseType) ? baseType : null;
    }

    private static int DecimalScale(string type) =>
        int.Parse(type[(type.IndexOf(',', StringComparison.Ordinal) + 1)..^1], NumberStyles.AllowLeadingWhite, CultureInfo.InvariantCulture);

    /// <summary>A scalar's text without SQL quoting ('' is one quote), or null for NULL.</summary>
    private static string? Unquote(string element)
    {
        if (element == "NULL")
        {
            return null;
        }

        if (element.Length >= 2 && element[0] == '\'' && element[^1] == '\'')
        {
            return element[1..^1].Replace("''", "'", StringComparison.Ordinal);
        }

        return element;
    }

    public static TheoryData<string, string, string> ScalarCases()
    {
        var data = new TheoryData<string, string, string>();
        foreach (Block block in Blocks.Value)
        {
            foreach (Column column in block.Columns)
            {
                if (CoveredType(column.Type) is not null && Unquote(column.Element) is string text)
                {
                    data.Add($"{block.File}:{column.Line} {block.Name}", column.Type, text);
                }
            }
        }

        return data;
    }

    public static TheoryData<string> RecordNames()
    {
        var data = new TheoryData<string>();
        foreach (Block block in Blocks.Value.Where(b => b.Kind == "row"))
        {
            data.Add(block.Name);
        }

        return data;
    }

    [Theory]
    [MemberData(nameof(ScalarCases))]
    public void Rust_canonical_text_parses_and_formats_back_unchanged(string vector, string type, string text)
    {
        Assert.True(text == RoundTrip(type, text), $"{vector}: {type} '{text}' formatted as '{RoundTrip(type, text)}'");
    }

    private static string RoundTrip(string type, string text)
    {
        CultureInfo inv = CultureInfo.InvariantCulture;
        switch (CoveredType(type))
        {
            case "DECIMAL":
                ExactDecimal d = ExactDecimal.Parse(text);
                Assert.Equal(DecimalScale(type), d.Scale);
                return d.ToString();
            case "INT8": return sbyte.Parse(text, NumberStyles.AllowLeadingSign, inv).ToString(inv);
            case "INT16": return short.Parse(text, NumberStyles.AllowLeadingSign, inv).ToString(inv);
            case "INT32": return int.Parse(text, NumberStyles.AllowLeadingSign, inv).ToString(inv);
            case "INT64": return long.Parse(text, NumberStyles.AllowLeadingSign, inv).ToString(inv);
            case "INT128": return Int128.Parse(text, NumberStyles.AllowLeadingSign, inv).ToString(inv);
            case "INT256": return Int256.Parse(text).ToString();
            case "UINT8": return byte.Parse(text, NumberStyles.None, inv).ToString(inv);
            case "UINT16": return ushort.Parse(text, NumberStyles.None, inv).ToString(inv);
            case "UINT32": return uint.Parse(text, NumberStyles.None, inv).ToString(inv);
            case "UINT64": return ulong.Parse(text, NumberStyles.None, inv).ToString(inv);
            case "UINT128": return UInt128.Parse(text, NumberStyles.None, inv).ToString(inv);
            case "UINT256": return UInt256.Parse(text).ToString();
            case "FLOAT128": return Float128.Parse(text).ToString();
            case "FLOAT256": return Float256.Parse(text).ToString();
            case "TIME WITH TIME ZONE": return TimeWithTimeZone.Parse(text).ToString();
            case "INTERVAL YEAR TO MONTH": return IntervalYearToMonth.Parse(text).ToString();
            case "HIERARCHY": return Hierarchy.Parse(text).ToString();
            case "UUID": return Guid.Parse(text).ToString("D", inv);
            default: throw new InvalidOperationException(type);
        }
    }

    [Fact]
    public void The_vector_files_hold_every_covered_type_so_no_type_is_silently_skipped()
    {
        HashSet<string> seen = ScalarCases().Select(row => CoveredType((string)row[1])!).ToHashSet();
        Assert.Empty(CoveredTypes.Except(seen));

        var decoded = new HashSet<string>();
        foreach (Block block in Blocks.Value.Where(b => b.Kind == "row"))
        {
            decoded.UnionWith(CheckRecord(block));
        }

        Assert.Empty(DecodedTypes.Except(decoded));
    }

    [Theory]
    [MemberData(nameof(RecordNames))]
    public void Fixed_width_slots_of_the_Rust_records_decode_to_the_values_of_their_text(string name)
    {
        CheckRecord(Blocks.Value.Single(b => b.Kind == "row" && b.Name == name));
    }

    /// <summary>Width in a record's fixed part (wiki "Type codes", record width), or 0 for a variable-width type.</summary>
    private static int FixedWidth(string type)
    {
        if (type.StartsWith("DECIMAL(", StringComparison.Ordinal))
        {
            return 16;
        }

        return type switch
        {
            "BOOLEAN" or "INT8" or "UINT8" => 1,
            "INT16" or "UINT16" or "FLOAT16" => 2,
            "INT32" or "UINT32" or "FLOAT32" or "DATE" or "INTERVAL YEAR TO MONTH" => 4,
            "INT64" or "UINT64" or "FLOAT64" or "TIME" or "TIMESTAMP" or "INTERVAL DAY TO SECOND" => 8,
            "INT128" or "UINT128" or "FLOAT128" or "TIME WITH TIME ZONE" or "TIMESTAMP WITH TIME ZONE" or "UUID" => 16,
            "INT256" or "UINT256" or "FLOAT256" => 32,
            _ => 0,
        };
    }

    /// <summary>
    /// Walks a row-record/1 vector: 8-byte header, null bitmap of ⌈n/8⌉ bytes padded to 8, then each fixed-width column
    /// at the next offset that is a multiple of min(width, 8). Checks each null bit and decodes the covered types.
    /// </summary>
    private static HashSet<string> CheckRecord(Block block)
    {
        var decoded = new HashSet<string>();
        byte[] bytes = block.Bytes;
        int n = block.Columns.Count;
        Assert.Equal(1, bytes[0]);
        Assert.Equal(n, BinaryPrimitives.ReadUInt16LittleEndian(bytes.AsSpan(2)));
        int bitmapLength = (((n + 7) / 8) + 7) / 8 * 8;
        int fixedStart = 8 + bitmapLength;
        int position = 0;
        for (int i = 0; i < n; i++)
        {
            Column column = block.Columns[i];
            string? text = Unquote(column.Element);
            bool nullBit = (bytes[8 + (i / 8)] & (1 << (i % 8))) != 0;
            Assert.True(nullBit == (text is null), $"{block.Name}: null bit of column {i}");
            int width = FixedWidth(column.Type);
            if (width == 0)
            {
                continue;
            }

            int align = Math.Min(width, 8);
            position = (position + align - 1) / align * align;
            ReadOnlySpan<byte> slot = bytes.AsSpan(fixedStart + position, width);
            position += width;
            if (text is null)
            {
                Assert.True(slot.IndexOfAnyExcept((byte)0) < 0, $"{block.Name}: NULL slot of column {i} is not zero");
                continue;
            }

            string? covered = CoveredType(column.Type);
            if (covered is not null)
            {
                DecodeAndCompare(covered, column.Type, slot, text, $"{block.Name} column {i} ({column.Type} {text})");
                decoded.Add(covered);
            }
        }

        return decoded;
    }

    private static void DecodeAndCompare(string covered, string type, ReadOnlySpan<byte> slot, string text, string what)
    {
        switch (covered)
        {
            case "DECIMAL":
                var fromBytes = new ExactDecimal(BinaryPrimitives.ReadInt128LittleEndian(slot), DecimalScale(type));
                ExactDecimal fromText = ExactDecimal.Parse(text);
                Assert.True((fromText.Coefficient, fromText.Scale) == (fromBytes.Coefficient, fromBytes.Scale), what);
                break;
            case "INT8": Integer<sbyte>(slot, text, what); break;
            case "INT16": Integer<short>(slot, text, what); break;
            case "INT32": Integer<int>(slot, text, what); break;
            case "INT64": Integer<long>(slot, text, what); break;
            case "INT128": Integer<Int128>(slot, text, what); break;
            case "UINT8": Integer<byte>(slot, text, what); break;
            case "UINT16": Integer<ushort>(slot, text, what); break;
            case "UINT32": Integer<uint>(slot, text, what); break;
            case "UINT64": Integer<ulong>(slot, text, what); break;
            case "UINT128": Integer<UInt128>(slot, text, what); break;
            case "INT256":
                Assert.True(Int256.Parse(text) == new Int256(ReadUInt128(slot[16..]), ReadUInt128(slot[..16])), what);
                break;
            case "UINT256":
                Assert.True(UInt256.Parse(text) == new UInt256(ReadUInt128(slot[16..]), ReadUInt128(slot[..16])), what);
                break;
            case "FLOAT128":
                Float128 f128 = Float128.FromBits(ReadUInt128(slot));
                Float128 t128 = Float128.Parse(text);
                Assert.True(Float128.IsNaN(t128) ? Float128.IsNaN(f128) : t128.ToBits() == f128.ToBits(), what);
                break;
            case "FLOAT256":
                Float256 f256 = Float256.FromBits(ReadUInt128(slot[16..]), ReadUInt128(slot[..16]));
                Float256 t256 = Float256.Parse(text);
                Assert.True(
                    Float256.IsNaN(t256) ? Float256.IsNaN(f256) : (t256.UpperBits, t256.LowerBits) == (f256.UpperBits, f256.LowerBits),
                    what);
                break;
            case "TIME WITH TIME ZONE":
                var time = new TimeWithTimeZone(BinaryPrimitives.ReadInt64LittleEndian(slot), BinaryPrimitives.ReadInt16LittleEndian(slot[8..]));
                TimeWithTimeZone parsedTime = TimeWithTimeZone.Parse(text);
                Assert.True((parsedTime.Ticks, parsedTime.OffsetMinutes) == (time.Ticks, time.OffsetMinutes), what);
                Assert.True(slot[10..].IndexOfAnyExcept((byte)0) < 0, what + ": reserved bytes");
                break;
            case "INTERVAL YEAR TO MONTH":
                Assert.True(IntervalYearToMonth.Parse(text) == new IntervalYearToMonth(BinaryPrimitives.ReadInt32LittleEndian(slot)), what);
                break;
            case "UUID":
                // RFC 9562's byte order is network order, which Guid(ReadOnlySpan<byte>, bigEndian: true) reads.
                Assert.True(Guid.Parse(text) == new Guid(slot, bigEndian: true), what);
                break;
            default:
                throw new InvalidOperationException(covered);
        }
    }

    private static UInt128 ReadUInt128(ReadOnlySpan<byte> littleEndian) => BinaryPrimitives.ReadUInt128LittleEndian(littleEndian);

    private static void Integer<T>(ReadOnlySpan<byte> slot, string text, string what)
        where T : IBinaryInteger<T>
    {
        bool unsigned = !T.IsNegative(T.Zero - T.One);
        Assert.True(T.Parse(text, NumberStyles.AllowLeadingSign, CultureInfo.InvariantCulture) == T.ReadLittleEndian(slot, unsigned), what);
    }

    /// <summary>
    /// row-key/1 encodes a UUID as its 16 bytes in RFC 9562 order, so keys sort by those bytes. UUIDv7 puts a 48-bit
    /// big-endian Unix millisecond timestamp first (RFC 9562, 5.7: "UUIDv7 values are created by allocating a Unix
    /// timestamp in milliseconds in the most significant 48 bits"), so byte order is creation order across milliseconds.
    /// <see href="https://learn.microsoft.com/en-us/dotnet/api/system.guid.createversion7"/> makes such a UUID from a
    /// timestamp, and <see href="https://learn.microsoft.com/en-us/dotnet/api/system.guid.tobytearray#system-guid-tobytearray(system-boolean)"/>
    /// with <c>bigEndian: true</c> gives the RFC byte order.
    /// </summary>
    [Fact]
    public void UUIDv7_keys_sort_by_their_RFC_bytes_in_timestamp_order()
    {
        var start = new DateTimeOffset(2026, 12, 9, 10, 0, 0, TimeSpan.Zero);
        var created = Enumerable.Range(0, 1000).Select(i => (Time: start.AddMilliseconds(i * 7), Id: Guid.CreateVersion7(start.AddMilliseconds(i * 7)))).ToList();
        var shuffled = created.ToArray();
        new Random(51).Shuffle(shuffled);
        Array.Sort(shuffled, (a, b) => a.Id.ToByteArray(bigEndian: true).AsSpan().SequenceCompareTo(b.Id.ToByteArray(bigEndian: true)));
        Assert.Equal(created.Select(c => c.Time), shuffled.Select(c => c.Time));
        Assert.All(created, c => Assert.Equal(7, c.Id.Version));
    }
}
