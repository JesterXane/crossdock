using System.Security.Cryptography;
using Crossdock.Messaging.Storage;
using static Crossdock.Messaging.Tests.TestRecords;

namespace Crossdock.Messaging.Tests;

public class OffsetMapTests
{
    [Fact]
    public void A_key_maps_to_its_latest_offset_and_an_unknown_key_is_not_found()
    {
        var map = new OffsetMap(64 * 1024);

        Assert.True(map.Put(Bytes("a"), 1));
        Assert.True(map.Put(Bytes("b"), 2));
        Assert.True(map.Put(Bytes("a"), 7));

        Assert.True(map.TryGet(Bytes("a"), out var a));
        Assert.Equal(7, a);
        Assert.True(map.TryGet(Bytes("b"), out var b));
        Assert.Equal(2, b);
        Assert.True(map.Put(Bytes("zero"), 0));
        Assert.True(map.TryGet(Bytes("zero"), out var zero));
        Assert.Equal(0, zero);
        Assert.False(map.TryGet(Bytes("c"), out _));
        Assert.True(map.Put([], 9)); // an empty key is a key
        Assert.Equal(4, map.Count);
    }

    [Theory]
    [InlineData(OffsetMap.MinBytes)]
    [InlineData(1000)]
    [InlineData(64 * 1024)]
    [InlineData(10 * 1024 * 1024)]
    public void The_map_never_uses_more_memory_than_its_budget_and_refuses_new_keys_when_full(long budget)
    {
        var map = new OffsetMap(budget);

        Assert.InRange(map.MemoryBytes, budget - 2 * OffsetMap.EntryBytes * Math.Log(budget), budget); // prime gaps are small
        Assert.Equal(map.Slots * (long)OffsetMap.EntryBytes, map.MemoryBytes);
        Assert.Equal((int)(map.Slots * OffsetMap.LoadFactor), map.Capacity);

        for (var i = 0; i < map.Capacity; i++)
            Assert.True(map.Put(Bytes($"key-{i}"), i));
        Assert.True(map.IsFull);
        Assert.False(map.Put(Bytes("one-too-many"), 1));
        Assert.True(map.Put(Bytes("key-0"), 1_000_000)); // a known key is still updated
        Assert.Equal(map.Capacity, map.Count);
        for (var i = 1; i < map.Capacity; i++)
        {
            Assert.True(map.TryGet(Bytes($"key-{i}"), out var offset));
            Assert.Equal(i, offset);
        }

        Assert.Equal(map.Slots * (long)OffsetMap.EntryBytes, map.MemoryBytes);
    }

    [Fact]
    public void Put_and_get_allocate_nothing_whatever_the_key_size()
    {
        var map = new OffsetMap(1024 * 1024);
        var keys = Enumerable.Range(0, 10_000).Select(i => Bytes($"a-rather-long-key-to-show-keys-are-not-stored-{i}-" + new string('x', i % 500))).ToArray();
        map.Put(keys[0], 0); // warm up (JIT, hashing)
        map.TryGet(keys[0], out _);

        var before = GC.GetAllocatedBytesForCurrentThread();
        for (var i = 0; i < keys.Length; i++)
            map.Put(keys[i], i);
        for (var i = 0; i < keys.Length; i++)
            map.TryGet(keys[i], out _);
        var allocated = GC.GetAllocatedBytesForCurrentThread() - before;

        Assert.Equal(0, allocated);
    }

    [Fact]
    public void Clear_empties_the_map_for_the_next_pass_and_keeps_its_buffer()
    {
        var map = new OffsetMap(64 * 1024);
        for (var i = 0; i < 500; i++)
            map.Put(Bytes($"key-{i}"), i);
        var memory = map.MemoryBytes;

        map.Clear();

        Assert.Equal(0, map.Count);
        Assert.Equal(500, map.PeakCount);
        Assert.Equal(memory, map.MemoryBytes);
        Assert.All(Enumerable.Range(0, 500), i => Assert.False(map.TryGet(Bytes($"key-{i}"), out _)));
        Assert.True(map.Put(Bytes("key-1"), 42));
        Assert.True(map.TryGet(Bytes("key-1"), out var offset));
        Assert.Equal(42, offset);
    }

    [Fact]
    public void Keys_are_identified_by_their_SHA_256_hash()
    {
        Assert.Equal(32, OffsetMap.HashBytes);
        Assert.Equal(SHA256.HashSizeInBytes + sizeof(long), OffsetMap.EntryBytes);

        // Keys that differ in one bit, or only in length, are different keys.
        var map = new OffsetMap(64 * 1024);
        map.Put([0x00], 1);
        map.Put([0x01], 2);
        map.Put([0x00, 0x00], 3);
        Assert.Equal(3, map.Count);
        Assert.True(map.TryGet([0x00], out var offset));
        Assert.Equal(1, offset);
    }

    [Fact]
    public void A_budget_below_the_minimum_or_above_the_largest_buffer_is_refused()
    {
        Assert.Throws<ArgumentOutOfRangeException>(() => new OffsetMap(OffsetMap.MinBytes - 1));
        Assert.Throws<ArgumentOutOfRangeException>(() => new OffsetMap(OffsetMap.MaxBytes + 1));
        Assert.Throws<ArgumentOutOfRangeException>(() => new OffsetMap(64 * 1024).Put(Bytes("k"), -1));
    }

    [Fact]
    public void The_log_cleaner_allocates_one_map_of_its_budget_and_defaults_to_128_MiB()
    {
        Assert.Equal(128L * 1024 * 1024, LogCleaner.DefaultOffsetMapBytes);
        var cleaner = new LogCleaner(TimeSpan.FromSeconds(1), TimeProvider.System, offsetMapBytes: 256 * 1024);
        Assert.InRange(cleaner.OffsetMapBytes, 255 * 1024, 256 * 1024);
    }
}
