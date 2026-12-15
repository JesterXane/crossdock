using System.Globalization;

namespace Crossdock.Resilience.Tests;

/// <summary>
/// The C# Xoshiro256** and SplitMix64 give the same values as crossdb-prims' rng.rs, checked against the same
/// reference file (crossdb/crates/crossdb-prims/testdata/rng/reference.txt, from the authors' C code), and
/// Lemire's bounded draw matches values the Rust pipeline drew in the shared vectors.
/// </summary>
public sealed class RandomTests
{
    private static List<(ulong Seed, ulong[] SplitMix, ulong[] Xoshiro)> Reference()
    {
        var lines = File.ReadAllLines(Repo.Path("crossdb", "crates", "crossdb-prims", "testdata", "rng", "reference.txt"));
        Assert.Equal(0, lines.Length % 5);
        ulong[] Hex(string line, string label)
        {
            Assert.StartsWith(label, line);
            return line[label.Length..].Split(' ', StringSplitOptions.RemoveEmptyEntries)
                .Select(v => ulong.Parse(v, NumberStyles.HexNumber, CultureInfo.InvariantCulture)).ToArray();
        }
        return lines.Chunk(5).Select(b => (Hex(b[0], "seed")[0], Hex(b[1], "splitmix64"), Hex(b[3], "xoshiro256starstar"))).ToList();
    }

    [Fact]
    public void SplitMix64_and_Xoshiro256StarStar_match_the_reference_values()
    {
        var all = Reference();
        Assert.Equal(4, all.Count);
        foreach (var (seed, splitmix, xoshiro) in all)
        {
            var sm = new SplitMix64(seed);
            Assert.Equal(splitmix, splitmix.Select(_ => sm.NextUInt64()).ToArray());
            var x = Xoshiro256StarStar.FromSeed(seed);
            Assert.Equal(xoshiro, xoshiro.Select(_ => x.NextUInt64()).ToArray());
        }
    }

    [Fact]
    public void Full_jitter_draws_match_the_rust_pipelines()
    {
        // pushback.vectors, seed 19: the backoffs 100 and then (after a pushback reset) 100 drew 78 and 48.
        var x = Xoshiro256StarStar.FromSeed(19);
        Assert.Equal(78UL, x.InRange(0, 100));
        Assert.Equal(48UL, x.InRange(0, 100));
    }

    [Fact]
    public void Bounded_draws_stay_in_range_and_reach_both_ends()
    {
        var x = Xoshiro256StarStar.FromSeed(1);
        var seen = new bool[4];
        for (var i = 0; i < 1_000; i++)
            seen[x.InRange(0, 3)] = true;
        Assert.All(seen, Assert.True);
        Assert.Equal(5UL, x.InRange(5, 5));
        _ = x.InRange(0, ulong.MaxValue);
        Assert.Throws<ArgumentOutOfRangeException>(() => x.Below(0));
        Assert.Throws<ArgumentOutOfRangeException>(() => x.InRange(2, 1));
    }
}
