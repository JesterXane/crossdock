using System.Text;
using Crossdock.Infrastructure.Types;

namespace Crossdock.Tests.Types;

public class HierarchyTests
{
    private static Hierarchy H(string text) => Hierarchy.Parse(text);

    [Theory]
    [InlineData("/", new long[0])]
    [InlineData("/1/", new long[] { 1 })]
    [InlineData("/1/3/", new long[] { 1, 3 })]
    [InlineData("/1/4.1/", new long[] { 1, 4, 1 })]
    [InlineData("/-1/", new long[] { -1 })]
    [InlineData("/0.-2.7/", new long[] { 0, -2, 7 })]
    [InlineData("/9223372036854775807/", new long[] { long.MaxValue })]
    [InlineData("/-9223372036854775808.-9223372036854775807/", new long[] { long.MinValue, long.MinValue + 1 })]
    public void Formats_and_parses_its_canonical_text(string text, long[] components)
    {
        var value = Hierarchy.Create(components);

        Assert.Equal(text, value.ToString());
        Assert.Equal(text, value.ToString(null, null));
        Assert.Equal(text.Length, value.GetTextLength());
        var utf8 = new byte[text.Length];
        Assert.True(value.TryFormat(utf8, out var bytes));
        Assert.Equal(text.Length, bytes);
        Assert.Equal(text, Encoding.UTF8.GetString(utf8));

        Assert.Equal(components, H(text).Components.ToArray());
        Assert.Equal(value, Hierarchy.Parse(Encoding.UTF8.GetBytes(text)));
    }

    [Fact]
    public void The_spec_example_is_the_node_between_siblings_3_and_5()
    {
        var parent = H("/1/");
        Assert.Equal(H("/1/4.1/"), parent.GetDescendant(H("/1/3/"), H("/1/5/")));
    }

    [Theory]
    [InlineData("")]
    [InlineData("1/")]
    [InlineData("/1")]
    [InlineData("//")]
    [InlineData("/1//")]
    [InlineData("/1//3/")]
    [InlineData("/2/")]
    [InlineData("/1/3.2.1/")]
    [InlineData("/1.1/")]
    [InlineData("/2.2/")]
    [InlineData("/4./")]
    [InlineData("/.1/")]
    [InlineData("/+1/")]
    [InlineData("/01/")]
    [InlineData("/-0.1/")]
    [InlineData("/00.1/")]
    [InlineData("/-/")]
    [InlineData("/ 1/")]
    [InlineData("/1 /")]
    [InlineData(" /1/")]
    [InlineData("/1/ ")]
    [InlineData("/9223372036854775808/")]
    [InlineData("/-9223372036854775809/")]
    [InlineData("/99999999999999999999999/")]
    [InlineData("/1,3/")]
    [InlineData("\\1\\")]
    public void Parse_rejects_invalid_text(string text)
    {
        Assert.False(Hierarchy.TryParse(text, out _));
        Assert.False(Hierarchy.TryParse(Encoding.UTF8.GetBytes(text), out _));
        Assert.Throws<FormatException>(() => Hierarchy.Parse(text));
    }

    [Fact]
    public void Create_checks_the_level_rule()
    {
        Assert.True(Hierarchy.IsValid([]));
        Assert.True(Hierarchy.IsValid([2, 3]));
        Assert.True(Hierarchy.IsValid([-3]));
        Assert.False(Hierarchy.IsValid([1, 2]));
        Assert.False(Hierarchy.IsValid([-2]));
        Assert.Throws<ArgumentException>(() => Hierarchy.Create([1, 4]));
        Assert.True(Hierarchy.Create([]).IsRoot);
        Assert.Equal(Hierarchy.Root, default);
        Assert.Equal("/", default(Hierarchy).ToString());
    }

    [Fact]
    public void Levels_end_at_odd_components()
    {
        Assert.Equal(0, Hierarchy.Root.GetLevel());
        Assert.Equal(1, H("/1/").GetLevel());
        Assert.Equal(2, H("/1/4.1/").GetLevel());
        Assert.Equal(3, H("/1/-2.0.-5/7/").GetLevel());
    }

    [Fact]
    public void Ancestors_drop_whole_levels()
    {
        var node = H("/1/4.1/2.-6.3/");
        Assert.Equal(node, node.GetAncestor(0));
        Assert.Equal(H("/1/4.1/"), node.Parent);
        Assert.Equal(H("/1/"), node.GetAncestor(2));
        Assert.Equal(Hierarchy.Root, node.GetAncestor(3));
        Assert.Null(node.GetAncestor(4));
        Assert.Null(Hierarchy.Root.Parent);
        Assert.Throws<ArgumentOutOfRangeException>(() => node.GetAncestor(-1));
    }

    [Fact]
    public void A_node_descends_from_its_ancestors_and_itself()
    {
        var node = H("/1/4.1/");
        Assert.True(node.IsDescendantOf(node));
        Assert.True(node.IsDescendantOf(H("/1/")));
        Assert.True(node.IsDescendantOf(Hierarchy.Root));
        Assert.False(node.IsDescendantOf(H("/1/4.1/1/")));
        Assert.False(node.IsDescendantOf(H("/3/")));
        Assert.False(H("/1/3/").IsDescendantOf(H("/1/4.1/")));
        Assert.False(H("/1/4.1/").IsDescendantOf(H("/1/5/")));
    }

    [Fact]
    public void Order_is_depth_first()
    {
        string[] expected =
        [
            "/",
            "/-1/",
            "/-1/1/",
            "/1/",
            "/1/-3/",
            "/1/1/",
            "/1/1/1/",
            "/1/2.1/",
            "/1/2.1/1/",
            "/1/2.2.1/",
            "/1/2.3/",
            "/1/3/",
            "/1/4.-1/",
            "/1/4.1/",
            "/1/5/",
            "/2.1/",
            "/3/",
        ];
        var shuffled = expected.Select(H).OrderBy(_ => Guid.NewGuid()).ToList();
        shuffled.Sort();
        Assert.Equal(expected, shuffled.Select(h => h.ToString()));

        for (var i = 0; i + 1 < expected.Length; i++)
        {
            Assert.True(H(expected[i]) < H(expected[i + 1]));
            Assert.True(H(expected[i + 1]) > H(expected[i]));
            Assert.True(H(expected[i]) <= H(expected[i]));
            Assert.True(H(expected[i]) >= H(expected[i]));
        }
    }

    [Fact]
    public void Every_descendant_sorts_between_a_node_and_its_next_sibling()
    {
        var node = H("/1/3/");
        var next = H("/1/5/");
        foreach (var descendant in new[] { "/1/3/1/", "/1/3/-7/", "/1/3/2.1/9/", "/1/3/999/" })
        {
            Assert.True(H(descendant) > node);
            Assert.True(H(descendant) < next);
            Assert.True(H(descendant) < H("/1/4.1/"));
        }
    }

    [Fact]
    public void Equality_and_hash_are_structural()
    {
        var a = H("/1/4.1/");
        var b = Hierarchy.Create([1, 4, 1]);
        Assert.Equal(a, b);
        Assert.True(a == b);
        Assert.False(a != b);
        Assert.Equal(a.GetHashCode(), b.GetHashCode());
        Assert.NotEqual(a, H("/1/4.3/"));
        Assert.Equal(0, a.CompareTo((object)b));
        Assert.Equal(1, a.CompareTo(null));
        Assert.Throws<ArgumentException>(() => a.CompareTo("x"));
    }

    [Theory]
    [InlineData("/1/", null, null, "/1/1/")]
    [InlineData("/1/", "/1/1/", null, "/1/3/")]
    [InlineData("/1/", "/1/2.1/", null, "/1/3/")]
    [InlineData("/1/", null, "/1/1/", "/1/-1/")]
    [InlineData("/1/", null, "/1/2.1/", "/1/1/")]
    [InlineData("/1/", "/1/1/", "/1/3/", "/1/2.1/")]
    [InlineData("/1/", "/1/3/", "/1/5/", "/1/4.1/")]
    [InlineData("/1/", "/1/1/", "/1/5/", "/1/3/")]
    [InlineData("/1/", "/1/2.1/", "/1/3/", "/1/2.3/")]
    [InlineData("/1/", "/1/1/", "/1/2.1/", "/1/2.-1/")]
    [InlineData("/1/", "/1/2.1/", "/1/2.3/", "/1/2.2.1/")]
    [InlineData("/", "/-1/", "/1/", "/0.1/")]
    [InlineData("/", null, "/-1/", "/-3/")]
    public void Get_descendant_finds_a_label_between_siblings(string parent, string? lower, string? upper, string expected)
    {
        Hierarchy? lo = lower is null ? null : H(lower);
        Hierarchy? up = upper is null ? null : H(upper);
        var child = H(parent).GetDescendant(lo, up);

        Assert.Equal(expected, child.ToString());
        Assert.Equal(H(parent), child.Parent);
        if (lo is { } l)
        {
            Assert.True(child > l);
            Assert.False(child.IsDescendantOf(l));
        }

        if (up is { } u)
        {
            Assert.True(child < u);
            Assert.False(child.IsDescendantOf(u));
        }
    }

    [Fact]
    public void Repeated_insertion_between_siblings_keeps_order()
    {
        var parent = H("/7/");
        var random = new Random(4);
        var children = new List<Hierarchy> { parent.GetDescendant(null, null) };
        for (var i = 0; i < 2000; i++)
        {
            var at = random.Next(children.Count + 1);
            Hierarchy? lower = at == 0 ? null : children[at - 1];
            Hierarchy? upper = at == children.Count ? null : children[at];
            var child = parent.GetDescendant(lower, upper);
            Assert.Equal(1, child.GetLevel() - parent.GetLevel());
            Assert.Equal(child, H(child.ToString()));
            children.Insert(at, child);
        }

        for (var i = 0; i + 1 < children.Count; i++)
        {
            Assert.True(children[i] < children[i + 1]);
            Assert.False(children[i + 1].IsDescendantOf(children[i]));
        }
    }

    [Fact]
    public void Get_descendant_checks_its_arguments()
    {
        var parent = H("/1/");
        Assert.Throws<ArgumentException>(() => parent.GetDescendant(H("/3/1/"), null));
        Assert.Throws<ArgumentException>(() => parent.GetDescendant(null, H("/1/1/1/")));
        Assert.Throws<ArgumentException>(() => parent.GetDescendant(H("/1/5/"), H("/1/3/")));
        Assert.Throws<ArgumentException>(() => parent.GetDescendant(H("/1/3/"), H("/1/3/")));
        Assert.Throws<OverflowException>(() => parent.GetDescendant(Hierarchy.Create([1, long.MaxValue]), null));
        Assert.Throws<OverflowException>(() => parent.GetDescendant(null, Hierarchy.Create([1, long.MinValue + 1])));
    }

    [Fact]
    public void Reparenting_replaces_the_old_prefix()
    {
        Assert.Equal(H("/5/2.1/3/"), H("/1/1/3/").GetReparentedValue(H("/1/1/"), H("/5/2.1/")));
        Assert.Equal(H("/3/"), H("/1/3/").GetReparentedValue(H("/1/"), Hierarchy.Root));
        Assert.Throws<ArgumentException>(() => H("/1/3/").GetReparentedValue(H("/3/"), Hierarchy.Root));
    }

    [Fact]
    public void Try_format_reports_a_short_destination_and_rejects_format_strings()
    {
        var value = H("/1/4.1/");
        Span<char> small = stackalloc char[6];
        Assert.False(value.TryFormat(small, out var written));
        Assert.Equal(0, written);
        Assert.Throws<FormatException>(() => value.ToString("G", null));
    }

    [Fact]
    public void Try_format_does_not_allocate()
    {
        var value = Hierarchy.Create([1, -4, long.MinValue, 7, long.MaxValue]);
        var chars = new char[value.GetTextLength()];
        var bytes = new byte[value.GetTextLength()];
        for (var round = 0; round < 2; round++)
        {
            var before = GC.GetAllocatedBytesForCurrentThread();
            for (var i = 0; i < 100; i++)
            {
                value.TryFormat(chars, out _);
                value.TryFormat(bytes, out _);
            }

            if (round == 1)
            {
                Assert.Equal(0, GC.GetAllocatedBytesForCurrentThread() - before);
            }
        }

        Assert.Equal(value.ToString(), new string(chars));
    }

    [Fact]
    public void Random_labels_round_trip_and_compare_like_their_components()
    {
        var random = new Random(237);
        var labels = new List<Hierarchy>();
        for (var i = 0; i < 2000; i++)
        {
            var components = new long[random.Next(0, 8)];
            for (var c = 0; c < components.Length; c++)
            {
                components[c] = random.Next(4) == 0 ? random.NextInt64(long.MinValue, long.MaxValue) : random.Next(-5, 6);
            }

            if (components.Length > 0)
            {
                components[^1] |= 1;
            }

            var label = Hierarchy.Create(components);
            Assert.Equal(label, H(label.ToString()));
            labels.Add(label);
        }

        foreach (var (a, b) in labels.Zip(labels.Skip(1)))
        {
            Assert.Equal(Math.Sign(a.Components.SequenceCompareTo(b.Components)), Math.Sign(a.CompareTo(b)));
        }
    }
}
