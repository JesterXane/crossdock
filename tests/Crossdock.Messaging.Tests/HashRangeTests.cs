using Crossdock.Messaging.Topics;

namespace Crossdock.Messaging.Tests;

public class HashRangeTests
{
    [Theory]
    [InlineData(1)]
    [InlineData(2)]
    [InlineData(3)]
    [InlineData(7)]
    [InlineData(8)]
    [InlineData(1024)]
    public void Equal_ranges_tile_the_whole_hash_space(int count)
    {
        var ranges = HashRange.Full.Divide(count);

        Assert.Equal(count, ranges.Count);
        Assert.True(HashRange.TileTheSpace(ranges));
        Assert.Equal(0UL, ranges[0].Start);
        Assert.Equal(ulong.MaxValue, ranges[^1].End);
        var widths = ranges.Select(r => r.Width).ToList();
        Assert.True(widths.Max() - widths.Min() <= 1);
    }

    [Fact]
    public void Eight_ranges_start_at_multiples_of_two_to_the_61()
    {
        Assert.Equal(Enumerable.Range(0, 8).Select(i => (ulong)i << 61), HashRange.Full.Divide(8).Select(r => r.Start));
    }

    [Fact]
    public void Gaps_overlaps_and_partial_cover_do_not_tile()
    {
        var halves = HashRange.Full.Divide(2);
        Assert.False(HashRange.TileTheSpace([halves[0]]));
        Assert.False(HashRange.TileTheSpace([halves[0], new HashRange(halves[1].Start + 1, ulong.MaxValue)]));
        Assert.False(HashRange.TileTheSpace([halves[0], new HashRange(halves[1].Start - 1, ulong.MaxValue)]));
        Assert.False(HashRange.TileTheSpace([halves[0], halves[0], halves[1]]));
        Assert.False(HashRange.TileTheSpace([]));
        Assert.True(HashRange.TileTheSpace([halves[1], halves[0]]));
    }

    [Fact]
    public void A_split_at_points_gives_contiguous_children_and_a_merge_gives_the_union()
    {
        var range = new HashRange(100, 199);
        var children = range.SplitAt([120, 150, 151]);

        Assert.Equal([new HashRange(100, 119), new HashRange(120, 149), new HashRange(150, 150), new HashRange(151, 199)], children);
        Assert.Equal(range, children[0].Merge(children[1]).Merge(children[2]).Merge(children[3]));
        Assert.Throws<ArgumentException>(() => children[0].Merge(children[2]));
    }

    [Theory]
    [InlineData(new ulong[] { 100 })]
    [InlineData(new ulong[] { 200 })]
    [InlineData(new ulong[] { 150, 150 })]
    [InlineData(new ulong[] { 160, 150 })]
    [InlineData(new ulong[] { 110, 120, 130, 140 })]
    [InlineData(new ulong[] { })]
    public void Invalid_split_points_are_refused(ulong[] points)
    {
        Assert.False(new HashRange(100, 199).CanSplitAt(points, 3));
    }

    [Fact]
    public void A_range_cannot_end_before_it_starts()
    {
        Assert.Throws<ArgumentException>(() => new HashRange(2, 1));
    }

    [Theory]
    [InlineData(0UL, long.MinValue)]
    [InlineData(0x7FFF_FFFF_FFFF_FFFFUL, -1L)]
    [InlineData(0x8000_0000_0000_0000UL, 0L)]
    [InlineData(ulong.MaxValue, long.MaxValue)]
    public void Stored_hash_bounds_flip_the_sign_bit_and_keep_the_order(ulong hash, long stored)
    {
        Assert.Equal(stored, OrderedHash.ToStored(hash));
        Assert.Equal(hash, OrderedHash.FromStored(stored));
    }

    [Fact]
    public void Stored_hash_bounds_sort_like_the_hashes()
    {
        var random = new Random(157);
        var hashes = Enumerable.Range(0, 1000).Select(_ => (ulong)random.NextInt64() * 2 + (ulong)random.Next(2)).Append(0UL).Append(ulong.MaxValue).ToList();
        Assert.Equal(hashes.Order(), hashes.OrderBy(OrderedHash.ToStored));
    }
}
