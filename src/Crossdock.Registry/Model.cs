namespace Crossdock.Registry;

/// <summary>An instance's status as it reports it, or <see cref="OutOfService"/> from an override (wiki
/// ARCH-Registry-Format, "Instances").</summary>
public enum InstanceStatus
{
    Starting,
    Up,
    Down,
    OutOfService,
}

/// <summary>The upper-case names the digest and the vectors use.</summary>
public static class InstanceStatusNames
{
    public static string Name(this InstanceStatus s) => s switch
    {
        InstanceStatus.Starting => "STARTING",
        InstanceStatus.Up => "UP",
        InstanceStatus.Down => "DOWN",
        _ => "OUT_OF_SERVICE",
    };

    public static InstanceStatus? FromName(string s) => s switch
    {
        "STARTING" => InstanceStatus.Starting,
        "UP" => InstanceStatus.Up,
        "DOWN" => InstanceStatus.Down,
        "OUT_OF_SERVICE" => InstanceStatus.OutOfService,
        _ => null,
    };
}

/// <summary>An admin's override and its stamp (wiki "Override stamps"). <c>OutOfService</c> false is a cleared
/// override.</summary>
public readonly record struct Override(bool OutOfService, ulong Revision, uint Node)
{
    /// <summary>Compares stamps: by revision, then node.</summary>
    public int CompareStamp(Override other)
    {
        var c = Revision.CompareTo(other.Revision);
        return c != 0 ? c : Node.CompareTo(other.Node);
    }
}

/// <summary>A UUID's 16 bytes in RFC 9562 order, compared unsigned byte by byte, so a later UUIDv7 is greater
/// (RFC 9562, section 5.7).</summary>
public readonly struct Uuid : IComparable<Uuid>, IEquatable<Uuid>
{
    private readonly ulong _hi;
    private readonly ulong _lo;

    private Uuid(ulong hi, ulong lo)
    {
        _hi = hi;
        _lo = lo;
    }

    /// <summary>The UUID of 16 bytes in RFC order.</summary>
    public static Uuid FromBytes(ReadOnlySpan<byte> b) =>
        new(System.Buffers.Binary.BinaryPrimitives.ReadUInt64BigEndian(b),
            System.Buffers.Binary.BinaryPrimitives.ReadUInt64BigEndian(b[8..]));

    /// <summary>A <see cref="Guid"/> as the rpc/1 codec carries it.</summary>
    public static Uuid FromGuid(Guid g)
    {
        Span<byte> b = stackalloc byte[16];
        g.TryWriteBytes(b, bigEndian: true, out _);
        return FromBytes(b);
    }

    public Guid ToGuid()
    {
        Span<byte> b = stackalloc byte[16];
        System.Buffers.Binary.BinaryPrimitives.WriteUInt64BigEndian(b, _hi);
        System.Buffers.Binary.BinaryPrimitives.WriteUInt64BigEndian(b[8..], _lo);
        return new Guid(b, bigEndian: true);
    }

    /// <summary>A UUIDv7 from a Unix time in milliseconds and 10 random bytes (RFC 9562, section 5.7).</summary>
    public static Uuid V7(ulong unixMs, ReadOnlySpan<byte> random)
    {
        Span<byte> b = stackalloc byte[16];
        Span<byte> ms = stackalloc byte[8];
        System.Buffers.Binary.BinaryPrimitives.WriteUInt64BigEndian(ms, unixMs);
        ms[2..].CopyTo(b);
        random[..10].CopyTo(b[6..]);
        b[6] = (byte)(0x70 | (b[6] & 0x0F));
        b[8] = (byte)(0x80 | (b[8] & 0x3F));
        return FromBytes(b);
    }

    /// <summary>The vectors' incarnation k: <c>00000000-0000-7000-8000-</c> and k as 12 hex digits.</summary>
    public static Uuid Vector(ulong k) => new(0x7000, 0x8000_0000_0000_0000UL | (k & 0xFFFF_FFFF_FFFF));

    /// <summary>The k of a vector incarnation, if this is one.</summary>
    public ulong? VectorNumber => _hi == 0x7000 && (_lo >> 48) == 0x8000 ? _lo & 0xFFFF_FFFF_FFFF : null;

    public int CompareTo(Uuid other)
    {
        var c = _hi.CompareTo(other._hi);
        return c != 0 ? c : _lo.CompareTo(other._lo);
    }

    public bool Equals(Uuid other) => _hi == other._hi && _lo == other._lo;

    public override bool Equals(object? obj) => obj is Uuid u && Equals(u);

    public override int GetHashCode() => HashCode.Combine(_hi, _lo);

    public static bool operator ==(Uuid a, Uuid b) => a.Equals(b);

    public static bool operator !=(Uuid a, Uuid b) => !a.Equals(b);

    /// <summary>The lower-case hyphenated form.</summary>
    public override string ToString() =>
        $"{_hi >> 32:x8}-{(_hi >> 16) & 0xFFFF:x4}-{_hi & 0xFFFF:x4}-{_lo >> 48:x4}-{_lo & 0xFFFF_FFFF_FFFF:x12}";
}

/// <summary>One process of a unit, as it registers itself (wiki "Instances").</summary>
public sealed record Instance(
    string Id,
    string Service,
    string Address,
    string Zone,
    string Cell,
    string Build,
    Uuid Incarnation,
    ulong Revision,
    InstanceStatus Status,
    Override? Override)
{
    /// <summary><see cref="InstanceStatus.OutOfService"/> when the override is set, else the reported status.</summary>
    public InstanceStatus Effective => Override is { OutOfService: true } ? InstanceStatus.OutOfService : Status;

    /// <summary>Compares versions: incarnation, then revision.</summary>
    public int CompareVersion(Instance other)
    {
        var c = Incarnation.CompareTo(other.Incarnation);
        return c != 0 ? c : Revision.CompareTo(other.Revision);
    }

    /// <summary>Merges a newer view of the same instance into <paramref name="held"/>: the record when its version is
    /// at least the held one's, the override when its stamp is greater.</summary>
    public static Instance Merge(Instance held, Instance incoming)
    {
        var result = incoming.CompareVersion(held) >= 0 ? incoming with { Override = held.Override } : held;
        if (incoming.Override is { } o && (result.Override is not { } h || o.CompareStamp(h) > 0))
            result = result with { Override = o };
        return result;
    }
}
