namespace Crossdock.Messaging.Exchanges.Routing;

/// <summary>
/// The words of a topic routing key or pattern, as RabbitMQ splits them: on every '.'. The empty string has no words;
/// adjacent dots make an empty word ("a..b" is "a", "", "b").
/// </summary>
internal static class TopicWords
{
    public const string One = "*";
    public const string ZeroOrMore = "#";

    public static string[] Split(string key) => key.Length == 0 ? [] : key.Split('.');
}

/// <summary>
/// The bindings of a topic exchange, as a trie of pattern words (RabbitMQ's design). A lookup walks the trie with the
/// routing key's words: an exact word follows its child, <c>*</c> consumes one word, and <c>#</c> consumes zero or more.
/// The cost depends on the key's length and the wildcards on the way, not on the number of bindings.
/// </summary>
/// <typeparam name="T">The destination a pattern leads to.</typeparam>
internal sealed class TopicTrie<T>
    where T : notnull
{
    private readonly Node _root = new();

    public int Count { get; private set; }

    public void Add(string pattern, T destination)
    {
        var node = _root;
        foreach (var word in TopicWords.Split(pattern))
        {
            node.Children ??= new Dictionary<string, Node>(StringComparer.Ordinal);
            if (!node.Children.TryGetValue(word, out var child))
                node.Children[word] = child = new Node();
            node = child;
        }

        (node.Destinations ??= []).Add(destination);
        Count++;
    }

    /// <summary>Adds the destination of every pattern that matches <paramref name="routingKey"/> to <paramref name="output"/>.</summary>
    public void Match(string routingKey, ICollection<T> output)
    {
        var words = TopicWords.Split(routingKey);
        var seen = new HashSet<(Node, int)>();
        Match(_root, words, 0, output, seen);
    }

    private static void Match(Node node, string[] words, int i, ICollection<T> output, HashSet<(Node, int)> seen)
    {
        // A node is reached at a word position once: '#' can reach the same state along many paths.
        if (!seen.Add((node, i)))
            return;

        if (i == words.Length && node.Destinations is { } destinations)
        {
            foreach (var destination in destinations)
                output.Add(destination);
        }

        if (node.Children is not { } children)
            return;

        if (children.TryGetValue(TopicWords.ZeroOrMore, out var hash))
        {
            for (var j = i; j <= words.Length; j++)
                Match(hash, words, j, output, seen);
        }

        if (i == words.Length)
            return;

        if (children.TryGetValue(TopicWords.One, out var star))
            Match(star, words, i + 1, output, seen);

        var word = words[i];
        if (word is not TopicWords.One and not TopicWords.ZeroOrMore && children.TryGetValue(word, out var exact))
            Match(exact, words, i + 1, output, seen);
    }

    private sealed class Node
    {
        public Dictionary<string, Node>? Children;
        public List<T>? Destinations;
    }
}

/// <summary>The plain recursive definition of topic matching, used to check the trie and as the benchmark's naive scan.</summary>
internal static class TopicMatcher
{
    public static bool Matches(string pattern, string routingKey) =>
        Matches(TopicWords.Split(pattern), 0, TopicWords.Split(routingKey), 0);

    private static bool Matches(string[] pattern, int p, string[] words, int w)
    {
        if (p == pattern.Length)
            return w == words.Length;
        if (pattern[p] == TopicWords.ZeroOrMore)
        {
            for (var skip = w; skip <= words.Length; skip++)
            {
                if (Matches(pattern, p + 1, words, skip))
                    return true;
            }

            return false;
        }

        if (w == words.Length)
            return false;
        return (pattern[p] == TopicWords.One || string.Equals(pattern[p], words[w], StringComparison.Ordinal))
            && Matches(pattern, p + 1, words, w + 1);
    }
}
