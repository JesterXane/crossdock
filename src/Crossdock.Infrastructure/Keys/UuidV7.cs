using System.Buffers.Binary;
using Microsoft.EntityFrameworkCore.ChangeTracking;
using Microsoft.EntityFrameworkCore.Metadata.Builders;
using Microsoft.EntityFrameworkCore.ValueGeneration;

namespace Crossdock.Infrastructure.Keys;

/// <summary>UUIDv7 keys: time-ordered, so new rows append to the primary key index and keyset paging follows creation order.</summary>
public static class UuidV7
{
    public static Guid New() => Guid.CreateVersion7();

    /// <summary>A UUIDv7 whose timestamp is <paramref name="time"/>'s now, so a simulated clock decides it like every other time.</summary>
    public static Guid New(TimeProvider time)
    {
        ArgumentNullException.ThrowIfNull(time);
        return Guid.CreateVersion7(time.GetUtcNow());
    }

    public static bool IsVersion7(Guid value) => value.Version == 7;

    /// <summary>
    /// A UUIDv7 with fixed bits instead of random ones, for seed data that must be the same on every build.
    /// The 48-bit timestamp is <paramref name="timestamp"/>; the 62 bits after the variant hold <paramref name="sequence"/>.
    /// </summary>
    public static Guid Deterministic(DateTimeOffset timestamp, ulong sequence)
    {
        Span<byte> bytes = stackalloc byte[16];
        var milliseconds = (ulong)timestamp.ToUnixTimeMilliseconds();
        BinaryPrimitives.WriteUInt64BigEndian(bytes[..8], milliseconds << 16);
        bytes[6] = 0x70; // version 7, rand_a = 0
        bytes[7] = 0x00;
        BinaryPrimitives.WriteUInt64BigEndian(bytes[8..], sequence & 0x3FFF_FFFF_FFFF_FFFF);
        bytes[8] |= 0x80; // RFC 9562 variant
        return new Guid(bytes, bigEndian: true);
    }
}

/// <summary>EF Core value generator that assigns <see cref="Guid.CreateVersion7()"/> to new entities.</summary>
public sealed class UuidV7ValueGenerator : ValueGenerator<Guid>
{
    public override bool GeneratesTemporaryValues => false;

    public override Guid Next(EntityEntry entry) => Guid.CreateVersion7();
}

public static class UuidV7PropertyBuilderExtensions
{
    /// <summary>Generates a UUIDv7 for the key when an entity is added without one.</summary>
    public static PropertyBuilder<Guid> HasUuidV7Generation(this PropertyBuilder<Guid> builder) =>
        builder.ValueGeneratedOnAdd().HasValueGenerator<UuidV7ValueGenerator>();
}
