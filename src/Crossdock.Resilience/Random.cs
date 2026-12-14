namespace Crossdock.Resilience;

// The jitter generator (wiki ARCH-Resilience-Policy-Format, "Backoff and jitter"; decision 2): Xoshiro256** seeded
// through SplitMix64, and Lemire's multiply-and-reject `Below`, bit for bit as crossdb-prims' rng.rs does them, so
// the shared vectors give the same draws in Rust and C#.

/// <summary>SplitMix64 (Steele, Lea and Flood, OOPSLA 2014), the seeder of <see cref="Xoshiro256StarStar"/>.</summary>
public struct SplitMix64(ulong seed)
{
    private ulong _state = seed;

    public ulong NextUInt64()
    {
        _state = unchecked(_state + 0x9E37_79B9_7F4A_7C15UL);
        var z = _state;
        z = unchecked((z ^ (z >> 30)) * 0xBF58_476D_1CE4_E5B9UL);
        z = unchecked((z ^ (z >> 27)) * 0x94D0_49BB_1331_11EBUL);
        return z ^ (z >> 31);
    }
}

/// <summary>
/// Xoshiro256** (Blackman and Vigna, "Scrambled Linear Pseudorandom Number Generators", ACM TOMS 47(4), 2021). Not
/// thread-safe: the pipeline that owns one draws from it under its lock.
/// </summary>
public sealed class Xoshiro256StarStar : IJitterSource
{
    private ulong _s0, _s1, _s2, _s3;

    private Xoshiro256StarStar(ulong s0, ulong s1, ulong s2, ulong s3) => (_s0, _s1, _s2, _s3) = (s0, s1, s2, s3);

    /// <summary>The generator seeded with four SplitMix64 outputs of <paramref name="seed"/>.</summary>
    public static Xoshiro256StarStar FromSeed(ulong seed)
    {
        var sm = new SplitMix64(seed);
        return new Xoshiro256StarStar(sm.NextUInt64(), sm.NextUInt64(), sm.NextUInt64(), sm.NextUInt64());
    }

    /// <summary>The generator seeded from the OS (<see cref="System.Security.Cryptography.RandomNumberGenerator"/>).</summary>
    public static Xoshiro256StarStar FromOs()
    {
        Span<byte> b = stackalloc byte[8];
        System.Security.Cryptography.RandomNumberGenerator.Fill(b);
        return FromSeed(BitConverter.ToUInt64(b));
    }

    public ulong NextUInt64()
    {
        var result = unchecked(ulong.RotateLeft(_s1 * 5, 7) * 9);
        var t = _s1 << 17;
        _s2 ^= _s0;
        _s3 ^= _s1;
        _s1 ^= _s2;
        _s0 ^= _s3;
        _s2 ^= t;
        _s3 = ulong.RotateLeft(_s3, 45);
        return result;
    }

    /// <summary>A uniform value from 0 to <paramref name="bound"/>, excluded (Lemire, ACM TOMACS 29(1), 2019).</summary>
    public ulong Below(ulong bound)
    {
        ArgumentOutOfRangeException.ThrowIfZero(bound);
        var high = Math.BigMul(NextUInt64(), bound, out var low);
        if (low < bound)
        {
            var threshold = unchecked(0UL - bound) % bound;
            while (low < threshold)
                high = Math.BigMul(NextUInt64(), bound, out low);
        }
        return high;
    }

    /// <summary>A uniform value from <paramref name="low"/> to <paramref name="high"/>, both included.</summary>
    public ulong InRange(ulong low, ulong high)
    {
        ArgumentOutOfRangeException.ThrowIfGreaterThan(low, high);
        var span = high - low;
        return span == ulong.MaxValue ? NextUInt64() : low + Below(span + 1);
    }
}

/// <summary>Where a full-jitter wait's draw comes from: <see cref="Xoshiro256StarStar"/>, or a fixed source in tests.</summary>
public interface IJitterSource
{
    /// <summary>A value from <paramref name="low"/> to <paramref name="high"/>, both included.</summary>
    ulong InRange(ulong low, ulong high);
}
