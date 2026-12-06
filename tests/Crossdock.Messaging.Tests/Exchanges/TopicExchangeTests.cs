using Crossdock.Messaging.Exchanges;
using static Crossdock.Messaging.Tests.ExchangeTestKit;

namespace Crossdock.Messaging.Tests.Exchanges;

/// <summary>
/// Done-when, topic exchange: dotted words, <c>*</c> matches exactly one word and <c>#</c> zero or more. Edge cases: '#'
/// matching zero words, "a.#.b", the empty routing key and adjacent dots (an empty word).
/// </summary>
public sealed class TopicExchangeTests
{
    /// <summary>Binds one queue per pattern, publishes one message per key and checks which queues got which messages.</summary>
    private static async Task AssertRoutesAsync(IReadOnlyList<(string Queue, string Pattern)> bindings, IReadOnlyList<(string Key, string[] Queues)> cases)
    {
        await using var host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { BackgroundServices = false });
        await host.DeclareExchangeAsync("topics", ExchangeType.Topic);
        foreach (var (queue, pattern) in bindings)
        {
            await host.DeclareQueueAsync(queue);
            await host.BindQueueAsync("topics", queue, Key(pattern));
        }

        var expected = bindings.ToDictionary(b => b.Queue, _ => new List<string>());
        foreach (var (key, queues) in cases)
        {
            var result = await host.PublishAsync("topics", key, $"<{key}>");
            if (queues.Length == 0)
            {
                Assert.True(result.IsFailure, $"'{key}' should route nowhere but went to {(result.IsSuccess ? string.Join(",", result.Value.Queues.Select(q => q.Queue)) : "")}");
                Assert.Equal(ExchangeErrorCode.Unroutable, result.Error.Code);
                continue;
            }

            Assert.True(result.IsSuccess, $"'{key}': {(result.IsFailure ? result.Error.Message : "")}");
            Assert.Equal(queues.Order(), result.Value.Queues.Select(q => q.Queue).Order());
            foreach (var queue in queues)
                expected[queue].Add($"<{key}>");
        }

        foreach (var (queue, values) in expected)
            Assert.Equal(values, await host.ValuesAsync(queue));
    }

    [Fact]
    public Task Star_matches_exactly_one_word() => AssertRoutesAsync(
        [("created", "orders.*.created"), ("one-word", "*")],
        [
            ("orders.eu.created", ["created"]),
            ("orders.created", []),
            ("orders.eu.west.created", []),
            ("orders", ["one-word"]),
            ("orders.eu", []),
        ]);

    [Fact]
    public Task Hash_matches_zero_or_more_words() => AssertRoutesAsync(
        [("orders-all", "orders.#"), ("everything", "#"), ("eu-any", "*.eu.#")],
        [
            ("orders", ["orders-all", "everything"]), // '#' matching zero words
            ("orders.eu", ["orders-all", "everything", "eu-any"]),
            ("orders.eu.created.today", ["orders-all", "everything", "eu-any"]),
            ("invoices.eu", ["everything", "eu-any"]),
            ("invoices", ["everything"]),
        ]);

    [Fact]
    public Task Hash_between_words_matches_any_number_of_words_between_them() => AssertRoutesAsync(
        [("a-b", "a.#.b")],
        [
            ("a.b", ["a-b"]),
            ("a.x.b", ["a-b"]),
            ("a.x.y.z.b", ["a-b"]),
            ("a.b.b", ["a-b"]),
            ("a.b.c", []),
            ("a", []),
            ("b", []),
        ]);

    [Fact]
    public Task The_empty_routing_key_has_no_words() => AssertRoutesAsync(
        [("hash", "#"), ("empty", ""), ("star", "*"), ("a", "a")],
        [
            ("", ["hash", "empty"]),
            ("a", ["hash", "star", "a"]),
        ]);

    [Fact]
    public Task Adjacent_dots_make_an_empty_word() => AssertRoutesAsync(
        [("a-star-b", "a.*.b"), ("a-hash", "a.#"), ("a-b", "a.b"), ("a-hash-b", "a.#.b"), ("a-empty-b", "a..b")],
        [
            ("a..b", ["a-star-b", "a-hash", "a-hash-b", "a-empty-b"]),
            ("a.b", ["a-hash", "a-b", "a-hash-b"]),
            ("a.", ["a-hash"]),
        ]);

    [Fact]
    public async Task A_queue_bound_with_several_matching_patterns_gets_the_message_once()
    {
        await using var host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { BackgroundServices = false });
        await host.DeclareExchangeAsync("topics", ExchangeType.Topic);
        await host.DeclareQueueAsync("q");
        foreach (var pattern in new[] { "orders.#", "*.eu", "#", "orders.eu" })
            await host.BindQueueAsync("topics", "q", Key(pattern));

        var routed = await host.PublishOkAsync("topics", "orders.eu", "once");

        Assert.Single(routed.Queues);
        Assert.Equal(["once"], await host.ValuesAsync("q"));
    }
}
