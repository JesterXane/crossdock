using Crossdock.Messaging.Exchanges.Routing;

namespace Crossdock.Messaging.Tests.Exchanges;

/// <summary>The topic trie, property-tested against the plain recursive definition of topic matching.</summary>
public sealed class TopicTrieTests
{
    private static readonly string[] PatternWords = ["a", "b", "c", "", "*", "#"];
    private static readonly string[] KeyWords = ["a", "b", "c", "", "*", "#"];

    private static string RandomKey(Random random, string[] words, int maxWords)
    {
        var count = random.Next(0, maxWords + 1);
        return string.Join('.', Enumerable.Range(0, count).Select(_ => words[random.Next(words.Length)]));
    }

    [Fact]
    public void The_trie_matches_exactly_the_patterns_the_naive_matcher_matches()
    {
        var random = new Random(158);
        for (var round = 0; round < 300; round++)
        {
            var patterns = Enumerable.Range(0, random.Next(1, 60)).Select(_ => RandomKey(random, PatternWords, 5)).ToList();
            var trie = new TopicTrie<int>();
            for (var i = 0; i < patterns.Count; i++)
                trie.Add(patterns[i], i);

            for (var k = 0; k < 100; k++)
            {
                var key = RandomKey(random, KeyWords, 6);
                var matched = new HashSet<int>();
                trie.Match(key, matched);
                var expected = Enumerable.Range(0, patterns.Count).Where(i => TopicMatcher.Matches(patterns[i], key)).ToHashSet();
                Assert.True(expected.SetEquals(matched),
                    $"key '{key}': trie [{string.Join(", ", matched.Order().Select(i => patterns[i]))}], naive [{string.Join(", ", expected.Order().Select(i => patterns[i]))}]");
            }
        }
    }

    [Theory]
    [InlineData("#", "", true)]
    [InlineData("#", "a.b.c", true)]
    [InlineData("a.#", "a", true)]
    [InlineData("#.a", "a", true)]
    [InlineData("a.#.b", "a.b", true)]
    [InlineData("a.#.b", "a.x.y.b", true)]
    [InlineData("a.#.b", "a.b.c", false)]
    [InlineData("#.#", "", true)]
    [InlineData("*", "", false)]
    [InlineData("*", "a", true)]
    [InlineData("", "", true)]
    [InlineData("", "a", false)]
    [InlineData("a.*.b", "a..b", true)]
    [InlineData("a..b", "a..b", true)]
    [InlineData("a..b", "a.b", false)]
    [InlineData("*.*", ".", true)]
    public void Edge_cases_match_as_in_RabbitMQ(string pattern, string key, bool matches)
    {
        var trie = new TopicTrie<string>();
        trie.Add(pattern, pattern);
        var found = new List<string>();
        trie.Match(key, found);

        Assert.Equal(matches, found.Count == 1);
        Assert.Equal(matches, TopicMatcher.Matches(pattern, key));
    }

    [Fact]
    public void A_lookup_with_ten_thousand_bindings_matches_the_naive_scan()
    {
        var random = new Random(7);
        var trie = new TopicTrie<int>();
        var patterns = new List<string>();
        for (var i = 0; i < 10_000; i++)
        {
            var pattern = $"region{random.Next(20)}.{(random.Next(4) == 0 ? "*" : "type" + random.Next(50))}.{(random.Next(5) == 0 ? "#" : "item" + random.Next(10))}";
            patterns.Add(pattern);
            trie.Add(pattern, i);
        }

        for (var k = 0; k < 200; k++)
        {
            var key = $"region{random.Next(20)}.type{random.Next(50)}.item{random.Next(10)}";
            var matched = new HashSet<int>();
            trie.Match(key, matched);
            Assert.True(matched.SetEquals(Enumerable.Range(0, patterns.Count).Where(i => TopicMatcher.Matches(patterns[i], key))));
        }
    }
}
