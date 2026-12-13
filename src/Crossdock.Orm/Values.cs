using System.Numerics;

namespace Crossdock.Orm;

// The value types of the DB 23 types .NET has no type for (JAM-963 decisions 11, 12 and 29; wiki ORM-CSharp-Output,
// "Type mapping"). Each holds the exact stored value (wiki CrossDB-Storage-Format, "Fixed-width values") and offers
// equality and conversion only, no arithmetic.

/// <summary>A <c>DECIMAL(p, s)</c> value: a signed 128-bit coefficient times 10^-scale (decision 11).</summary>
public readonly struct Decimal128 : IEquatable<Decimal128>
{
    /// <summary>The largest precision CrossDB holds: 38 digits.</summary>
    public const int MaxPrecision = 38;

    /// <summary>A value of <paramref name="coefficient"/> × 10^−<paramref name="scale"/>.</summary>
    public Decimal128(Int128 coefficient, byte scale)
    {
        if (scale > MaxPrecision)
        {
            throw new ArgumentOutOfRangeException(nameof(scale), scale, "a DECIMAL scale is at most 38");
        }
        Coefficient = coefficient;
        Scale = scale;
    }

    /// <summary>The coefficient, as stored.</summary>
    public Int128 Coefficient { get; }

    /// <summary>The scale: the digits after the decimal point.</summary>
    public byte Scale { get; }

    /// <summary>The same value as a <see cref="decimal"/>, exactly.</summary>
    /// <exception cref="OverflowException">When <see cref="decimal"/> can't hold it: a coefficient past 96 bits, or a
    /// scale past 28.</exception>
    public decimal ToDecimal()
    {
        var magnitude = Coefficient < 0 ? (UInt128)(-(Coefficient + 1)) + 1 : (UInt128)Coefficient;
        if (Scale > 28 || magnitude >> 96 != 0)
        {
            throw new OverflowException($"{this} does not fit System.Decimal (96-bit coefficient, scale at most 28)");
        }
        var lo = (int)(uint)magnitude;
        var mid = (int)(uint)(magnitude >> 32);
        var hi = (int)(uint)(magnitude >> 64);
        return new decimal(lo, mid, hi, Coefficient < 0, Scale);
    }

    /// <summary>A <see cref="decimal"/> at <paramref name="scale"/>, exactly.</summary>
    /// <exception cref="ArgumentException">When the value has more digits after the point than
    /// <paramref name="scale"/>.</exception>
    public static Decimal128 FromDecimal(decimal value, byte scale)
    {
        if (scale > MaxPrecision)
        {
            throw new ArgumentOutOfRangeException(nameof(scale), scale, "a DECIMAL scale is at most 38");
        }
        Span<int> bits = stackalloc int[4];
        decimal.GetBits(value, bits);
        var from = (bits[3] >> 16) & 0xFF;
        var negative = bits[3] < 0;
        var magnitude = ((UInt128)(uint)bits[2] << 64) | ((UInt128)(uint)bits[1] << 32) | (uint)bits[0];
        if (from > scale)
        {
            for (var i = scale; i < from; i++)
            {
                var (q, r) = UInt128.DivRem(magnitude, 10);
                if (r != 0)
                {
                    throw new ArgumentException($"{value} has more than {scale} digits after the point", nameof(value));
                }
                magnitude = q;
            }
        }
        else
        {
            for (var i = from; i < scale; i++)
            {
                magnitude = checked(magnitude * 10);
            }
        }
        var coefficient = checked((Int128)magnitude);
        return new Decimal128(negative ? -coefficient : coefficient, scale);
    }

    /// <inheritdoc />
    public bool Equals(Decimal128 other) => Coefficient == other.Coefficient && Scale == other.Scale;

    /// <inheritdoc />
    public override bool Equals(object? obj) => obj is Decimal128 d && Equals(d);

    /// <inheritdoc />
    public override int GetHashCode() => HashCode.Combine(Coefficient, Scale);

    /// <summary>The value in plain decimal notation, with exactly <see cref="Scale"/> digits after the point.</summary>
    public override string ToString()
    {
        var digits = BigInteger.Abs((BigInteger)Coefficient).ToString(System.Globalization.CultureInfo.InvariantCulture);
        if (Scale > 0)
        {
            digits = digits.PadLeft(Scale + 1, '0');
            digits = digits[..^Scale] + "." + digits[^Scale..];
        }
        return Coefficient < 0 ? "-" + digits : digits;
    }

    /// <summary>Equality of coefficient and scale: 1.0 and 1.00 differ, as stored.</summary>
    public static bool operator ==(Decimal128 left, Decimal128 right) => left.Equals(right);

    /// <summary>Inequality of coefficient or scale.</summary>
    public static bool operator !=(Decimal128 left, Decimal128 right) => !left.Equals(right);
}

/// <summary>An <c>INT256</c> value: two's complement, as four little-endian 64-bit words.</summary>
public readonly record struct Int256(ulong W0, ulong W1, ulong W2, ulong W3);

/// <summary>A <c>UINT256</c> value, as four little-endian 64-bit words.</summary>
public readonly record struct UInt256(ulong W0, ulong W1, ulong W2, ulong W3);

/// <summary>A <c>FLOAT128</c> value: its IEEE 754 binary128 bit pattern.</summary>
public readonly record struct Float128(UInt128 Bits);

/// <summary>A <c>FLOAT256</c> value: its IEEE 754 binary256 bit pattern, low half first.</summary>
public readonly record struct Float256(UInt128 Low, UInt128 High);

/// <summary>A <c>TIME WITH TIME ZONE</c> value: a local time of day and its offset from UTC in minutes.</summary>
public readonly record struct TimeTz(TimeOnly Time, short OffsetMinutes);

/// <summary>An <c>INTERVAL YEAR TO MONTH</c> value: a signed number of months (decision 29).</summary>
public readonly record struct IntervalYm(int Months);

/// <summary>A <c>HIERARCHY</c> value: an ORDPATH label, its signed 64-bit components from the root down.</summary>
public readonly struct Hierarchy : IEquatable<Hierarchy>
{
    private readonly long[]? _components;

    /// <summary>A label of <paramref name="components"/>; empty for the root.</summary>
    public Hierarchy(ReadOnlySpan<long> components) => _components = components.ToArray();

    /// <summary>The components, from the root down.</summary>
    public ReadOnlySpan<long> Components => _components;

    /// <summary>Decodes the stored bytes: the components' <c>ord-int</c> codes, back to back (wiki
    /// CrossDB-Storage-Format, "Hierarchy values").</summary>
    /// <exception cref="FormatException">Bytes that are not shortest <c>ord-int</c> codes.</exception>
    public static Hierarchy Decode(ReadOnlySpan<byte> bytes)
    {
        var list = new List<long>();
        var at = 0;
        while (at < bytes.Length)
        {
            list.Add(OrdInt.Decode(bytes[at..], at, out var used));
            at += used;
        }
        return new Hierarchy(System.Runtime.InteropServices.CollectionsMarshal.AsSpan(list));
    }

    /// <inheritdoc />
    public bool Equals(Hierarchy other) => Components.SequenceEqual(other.Components);

    /// <inheritdoc />
    public override bool Equals(object? obj) => obj is Hierarchy h && Equals(h);

    /// <inheritdoc />
    public override int GetHashCode()
    {
        var h = new HashCode();
        foreach (var c in Components)
        {
            h.Add(c);
        }
        return h.ToHashCode();
    }

    /// <summary>The label as <c>/1/2/</c>.</summary>
    public override string ToString() =>
        "/" + string.Concat(_components?.Select(c => c.ToString(System.Globalization.CultureInfo.InvariantCulture) + "/") ?? []);

    /// <summary>Equality of components.</summary>
    public static bool operator ==(Hierarchy left, Hierarchy right) => left.Equals(right);

    /// <summary>Inequality of components.</summary>
    public static bool operator !=(Hierarchy left, Hierarchy right) => !left.Equals(right);
}

/// <summary>A <c>NODE</c> or <c>EDGE</c> value, owned: its graph ID, label ID and key bytes (<c>row-key/1</c> of its
/// key columns).</summary>
public sealed class GraphElement : IEquatable<GraphElement>
{
    private readonly byte[] _key;

    /// <summary>An element of graph <paramref name="graph"/>, label <paramref name="label"/>, with key
    /// <paramref name="key"/>.</summary>
    public GraphElement(ulong graph, uint label, ReadOnlySpan<byte> key)
    {
        Graph = graph;
        Label = label;
        _key = key.ToArray();
    }

    /// <summary>The graph ID.</summary>
    public ulong Graph { get; }

    /// <summary>The label ID.</summary>
    public uint Label { get; }

    /// <summary>The key's <c>row-key/1</c> bytes.</summary>
    public ReadOnlySpan<byte> Key => _key;

    /// <inheritdoc />
    public bool Equals(GraphElement? other) =>
        other is not null && Graph == other.Graph && Label == other.Label && Key.SequenceEqual(other.Key);

    /// <inheritdoc />
    public override bool Equals(object? obj) => obj is GraphElement g && Equals(g);

    /// <inheritdoc />
    public override int GetHashCode() => HashCode.Combine(Graph, Label, _key.Length);
}

/// <summary>A <c>NODE</c> or <c>EDGE</c> value read in place from a batch.</summary>
public readonly ref struct GraphElementRef
{
    internal GraphElementRef(ulong graph, uint label, ReadOnlySpan<byte> key)
    {
        Graph = graph;
        Label = label;
        Key = key;
    }

    /// <summary>The graph ID.</summary>
    public ulong Graph { get; }

    /// <summary>The label ID.</summary>
    public uint Label { get; }

    /// <summary>The key's <c>row-key/1</c> bytes, in the batch.</summary>
    public ReadOnlySpan<byte> Key { get; }

    /// <summary>An owned copy.</summary>
    public GraphElement ToElement() => new(Graph, Label, Key);
}

/// <summary><c>ord-int</c>, CrossDB's order-preserving code for a signed 64-bit integer (wiki CrossDB-Storage-Format,
/// "Hierarchy values").</summary>
internal static class OrdInt
{
    /// <summary>Decodes one code at the start of <paramref name="input"/>; <paramref name="at"/> is its offset, for
    /// errors. Rejects a tag outside 0x77 to 0x88, a short input and a code that is not the shortest.</summary>
    public static long Decode(ReadOnlySpan<byte> input, int at, out int used)
    {
        var tag = input[0];
        bool negative;
        int n;
        if (tag is >= 0x80 and <= 0x88)
        {
            negative = false;
            n = tag - 0x80;
        }
        else if (tag is >= 0x77 and <= 0x7F)
        {
            negative = true;
            n = 0x7F - tag;
        }
        else
        {
            throw new FormatException($"offset {at}: ord-int tag 0x{tag:X2} is outside 0x77 to 0x88");
        }
        if (input.Length < 1 + n)
        {
            throw new FormatException($"offset {at}: the input ends inside an ord-int code");
        }
        ulong u = negative ? ulong.MaxValue : 0;
        for (var i = 0; i < n; i++)
        {
            u = (u << 8) | input[1 + i];
        }
        if (negative != ((long)u < 0))
        {
            throw new FormatException($"offset {at}: ord-int code's sign does not match its tag");
        }
        var magnitude = negative ? ~u : u;
        var needed = (64 - BitOperations.LeadingZeroCount(magnitude) + 7) / 8;
        if (needed != n)
        {
            throw new FormatException($"offset {at}: ord-int code is not the shortest for its value");
        }
        used = 1 + n;
        return (long)u;
    }
}
