using Crossdock.Messaging.Data.Entities;
using Crossdock.Messaging.Exchanges;
using Crossdock.Messaging.Storage;
using Crossdock.Messaging.Topics;
using Microsoft.EntityFrameworkCore;
using static Crossdock.Messaging.Tests.ExchangeTestKit;

namespace Crossdock.Messaging.Tests.Exchanges;

/// <summary>Declare, delete, bind and unbind: validation, idempotence, typed errors and the rows they write.</summary>
public sealed class ExchangeCommandTests
{
    private static Task<MessagingTestHost> StartAsync() => MessagingTestHost.StartAsync(new MessagingTestHostOptions { BackgroundServices = false });

    [Fact]
    public async Task Declaring_an_exchange_creates_its_log_topic_and_is_idempotent()
    {
        await using var host = await StartAsync();
        var first = await host.DeclareExchangeAsync("orders", ExchangeType.Topic, partitions: 2);
        var again = await host.DeclareExchangeAsync("orders", ExchangeType.Topic);
        var otherType = await host.ExchangeAsync(c => c.HandleAsync(new DeclareExchange("orders", ExchangeType.Direct)));

        Assert.Equal(first.Id, again.Id);
        Assert.Equal(ExchangeErrorCode.AlreadyExists, otherType.Error.Code);
        var log = await host.TopicAsync("__exchange.orders");
        Assert.Equal(first.TopicId, log.Id);
        Assert.Equal(2, log.Layout.Active.Count);
        Assert.Equal(long.MaxValue, log.Definition.Config.RetentionMs); // no retention of its own: only the hold deletes
    }

    [Theory]
    [InlineData("has space")]
    [InlineData("slash/name")]
    [InlineData("ü")]
    public async Task Invalid_exchange_and_queue_names_are_refused(string name)
    {
        await using var host = await StartAsync();

        var exchange = await host.ExchangeAsync(c => c.HandleAsync(new DeclareExchange(name, ExchangeType.Fanout)));
        var queue = await host.ExchangeAsync(c => c.HandleAsync(new DeclareQueue(name)));

        Assert.Equal(ExchangeErrorCode.InvalidName, exchange.Error.Code);
        Assert.Equal(ExchangeErrorCode.InvalidName, queue.Error.Code);
    }

    [Fact]
    public async Task Exchange_logs_and_queues_refuse_compaction_and_a_missing_alternate_is_refused()
    {
        await using var host = await StartAsync();

        var compactedExchange = await host.ExchangeAsync(c => c.HandleAsync(new DeclareExchange("e", ExchangeType.Fanout, Config: LogConfig.Default with { CleanupPolicy = CleanupPolicy.Compact })));
        var sizedExchange = await host.ExchangeAsync(c => c.HandleAsync(new DeclareExchange("e", ExchangeType.Fanout, Config: LogConfig.Default with { RetentionBytes = 10_000 })));
        var compactedQueue = await host.ExchangeAsync(c => c.HandleAsync(new DeclareQueue("q", Config: LogConfig.Default with { CleanupPolicy = CleanupPolicy.DeleteAndCompact })));
        var noAlternate = await host.ExchangeAsync(c => c.HandleAsync(new DeclareExchange("e", ExchangeType.Fanout, "missing")));
        var self = await host.ExchangeAsync(c => c.HandleAsync(new DeclareExchange("e", ExchangeType.Fanout, "e")));

        Assert.Equal(ExchangeErrorCode.InvalidConfig, compactedExchange.Error.Code);
        Assert.Equal(ExchangeErrorCode.InvalidConfig, sizedExchange.Error.Code);
        Assert.Equal(ExchangeErrorCode.InvalidConfig, compactedQueue.Error.Code);
        Assert.Equal(ExchangeErrorCode.ExchangeNotFound, noAlternate.Error.Code);
        Assert.Equal(ExchangeErrorCode.InvalidName, self.Error.Code);
    }

    [Fact]
    public async Task Declaring_a_queue_creates_its_topic_and_is_idempotent()
    {
        await using var host = await StartAsync();
        var queue = await host.DeclareQueueAsync("orders", partitions: 3);
        var again = await host.ExchangeAsync(c => c.HandleAsync(new DeclareQueue("orders")));
        var different = await host.ExchangeAsync(c => c.HandleAsync(new DeclareQueue("orders", Config: TestConfigs.Small(segmentBytes: 4096))));

        Assert.Equal(queue.Id, again.Value.Id);
        Assert.Equal(ExchangeErrorCode.AlreadyExists, different.Error.Code);
        var topic = await host.TopicAsync("__queue.orders");
        Assert.Equal(queue.TopicId, topic.Id);
        Assert.Equal(3, topic.Layout.Active.Count);
    }

    [Fact]
    public async Task User_topic_commands_refuse_reserved_names()
    {
        await using var host = await StartAsync();
        await host.DeclareQueueAsync("orders");
        await using var scope = host.Scope(Actor);
        var topics = scope.Get<TopicCommands>();

        var create = await topics.HandleAsync(new CreateTopic("__mine"));
        var change = await topics.HandleAsync(new ChangeTopic("__queue.orders", Config: LogConfig.Default));
        var delete = await topics.HandleAsync(new DeleteTopic("__queue.orders"));

        Assert.All([create.Error, change.Error, delete.Error], e => Assert.Equal(TopicErrorCode.InvalidName, e.Code));
        Assert.NotNull(await host.Get<Broker.MessageBroker>().GetTopicAsync("__queue.orders"));
    }

    [Fact]
    public async Task A_rule_that_does_not_fit_the_exchange_type_is_refused()
    {
        await using var host = await StartAsync();
        await host.DeclareQueueAsync("q");
        foreach (var type in Enum.GetValues<ExchangeType>())
            await host.DeclareExchangeAsync(type.ToString().ToLowerInvariant(), type);

        async Task<ExchangeErrorCode?> BindAsync(string exchange, BindingRule rule)
        {
            var result = await host.ExchangeAsync(c => c.HandleAsync(new Bind(exchange, new BindingDestination.ToQueue("q"), rule)));
            return result.IsSuccess ? null : result.Error.Code;
        }

        Assert.Equal(ExchangeErrorCode.InvalidRule, await BindAsync("direct", new BindingRule.Fanout()));
        Assert.Equal(ExchangeErrorCode.InvalidRule, await BindAsync("topic", new BindingRule.Weight(1)));
        Assert.Equal(ExchangeErrorCode.InvalidRule, await BindAsync("headers", Key("x")));
        Assert.Equal(ExchangeErrorCode.InvalidRule, await BindAsync("fanout", Key("x")));
        Assert.Equal(ExchangeErrorCode.InvalidRule, await BindAsync("consistenthash", new BindingRule.Weight(0)));
        Assert.Equal(ExchangeErrorCode.InvalidRule, await BindAsync("consistenthash", new BindingRule.Weight(1001)));
        Assert.Equal(ExchangeErrorCode.InvalidRule, await BindAsync("topic", Key(new string('a', 256))));
        Assert.Equal(ExchangeErrorCode.QueueNotFound, (await host.ExchangeAsync(c => c.HandleAsync(new Bind("direct", new BindingDestination.ToQueue("nope"), Key("x"))))).Error.Code);
        Assert.Equal(ExchangeErrorCode.ExchangeNotFound, await BindAsync("nope", Key("x")));
    }

    [Fact]
    public async Task Duplicate_bindings_are_refused()
    {
        await using var host = await StartAsync();
        await host.DeclareQueueAsync("q");
        await host.DeclareExchangeAsync("direct", ExchangeType.Direct);
        await host.DeclareExchangeAsync("headers", ExchangeType.Headers);
        await host.DeclareExchangeAsync("hash", ExchangeType.ConsistentHash);
        await host.BindQueueAsync("direct", "q", Key("a"));
        await host.BindQueueAsync("headers", "q", Headers(HeaderMatchMode.All, ("x", "1"), ("y", "2")));
        await host.BindQueueAsync("hash", "q", new BindingRule.Weight(5));

        async Task<ExchangeErrorCode?> BindAsync(string exchange, BindingRule rule)
        {
            var result = await host.ExchangeAsync(c => c.HandleAsync(new Bind(exchange, new BindingDestination.ToQueue("q"), rule)));
            return result.IsSuccess ? null : result.Error.Code;
        }

        Assert.Equal(ExchangeErrorCode.BindingExists, await BindAsync("direct", Key("a")));
        Assert.Null(await BindAsync("direct", Key("b")));
        Assert.Equal(ExchangeErrorCode.BindingExists, await BindAsync("headers", Headers(HeaderMatchMode.All, ("y", "2"), ("x", "1"))));
        Assert.Null(await BindAsync("headers", Headers(HeaderMatchMode.Any, ("y", "2"), ("x", "1"))));
        Assert.Equal(ExchangeErrorCode.BindingExists, await BindAsync("hash", new BindingRule.Weight(9)));

        var unbindMissing = await host.ExchangeAsync(c => c.HandleAsync(new Unbind("direct", new BindingDestination.ToQueue("q"), Key("zzz"))));
        Assert.Equal(ExchangeErrorCode.BindingNotFound, unbindMissing.Error.Code);
    }

    [Fact]
    public async Task Concurrent_duplicate_binds_leave_exactly_one_binding()
    {
        await using var host = await StartAsync();
        await host.DeclareQueueAsync("q");
        await host.DeclareExchangeAsync("direct", ExchangeType.Direct);

        var results = await Task.WhenAll(Enumerable.Range(0, 8).Select(_ => Task.Run(() =>
            host.ExchangeAsync(c => c.HandleAsync(new Bind("direct", new BindingDestination.ToQueue("q"), Key("same")))))));

        Assert.Single(results, r => r.IsSuccess);
        Assert.All(results.Where(r => r.IsFailure), r => Assert.Equal(ExchangeErrorCode.BindingExists, r.Error.Code));
        await using var scope = host.Scope();
        Assert.Equal(1, await scope.Db().Bindings.CountAsync());
    }

    [Fact]
    public async Task Each_binding_has_exactly_one_destination_row_and_the_rule_rows_of_its_exchange_type()
    {
        await using var host = await StartAsync();
        await host.DeclareQueueAsync("q");
        await host.DeclareExchangeAsync("direct", ExchangeType.Direct);
        await host.DeclareExchangeAsync("headers", ExchangeType.Headers);
        await host.DeclareExchangeAsync("fanout", ExchangeType.Fanout);
        await host.DeclareExchangeAsync("hash", ExchangeType.ConsistentHash);
        var direct = await host.BindQueueAsync("direct", "q", Key("k"));
        var headers = await host.BindQueueAsync("headers", "q", Headers(HeaderMatchMode.AnyWithX, ("x-a", "1"), ("b", "2")));
        var fanout = await host.BindExchangeAsync("fanout", "direct", new BindingRule.Fanout());
        var hash = await host.BindQueueAsync("hash", "q", new BindingRule.Weight(7));

        await using var scope = host.Scope();
        var db = scope.Db();
        foreach (var binding in new[] { direct, headers, fanout, hash })
        {
            var destinations = await db.BindingQueueTargets.CountAsync(t => t.BindingId == binding.Id) + await db.BindingExchangeTargets.CountAsync(t => t.BindingId == binding.Id);
            Assert.Equal(1, destinations);
        }

        Assert.Equal("k", (await db.BindingRoutingKeys.SingleAsync(k => k.BindingId == direct.Id)).Pattern);
        Assert.Equal(ExchangeCodes.AnyWithX, (await db.BindingHeaderModes.SingleAsync(m => m.BindingId == headers.Id)).ModeCode);
        Assert.Equal(2, await db.BindingHeaderArgs.CountAsync(a => a.BindingId == headers.Id));
        Assert.Equal(7, (await db.BindingWeights.SingleAsync(w => w.BindingId == hash.Id)).Weight);
        Assert.Equal(0, await db.BindingRoutingKeys.CountAsync(k => k.BindingId == fanout.Id));
        Assert.Equal(0, await db.BindingWeights.CountAsync(k => k.BindingId == direct.Id));

        // The change log records the binding rows (rule 7).
        var logged = await db.Set<Crossdock.Infrastructure.ChangeLog.Change>().Where(c => c.Operation == "I").Select(c => c.TableName).Distinct().ToListAsync();
        Assert.Contains("messaging_bindings", logged);
        Assert.Contains("messaging_binding_header_args", logged);
    }

    [Fact]
    public async Task A_binding_row_without_a_destination_is_rejected_when_loaded()
    {
        await using var host = await StartAsync();
        var exchange = await host.DeclareExchangeAsync("direct", ExchangeType.Direct);
        await using var scope = host.Scope(Actor);
        var db = scope.Db();
        var binding = new Binding { Id = Guid.CreateVersion7(), ExchangeId = exchange.Id, CreatedAt = DateTime.UtcNow };
        db.Bindings.Add(binding);
        db.BindingRoutingKeys.Add(new BindingRoutingKey { BindingId = binding.Id, Pattern = "k" });
        await db.SaveChangesAsync();

        var error = await Assert.ThrowsAsync<InvalidOperationException>(() => scope.Get<ExchangeRegistry>().LoadSnapshotAsync(exchange.Id));
        Assert.Contains("no destination", error.Message, StringComparison.Ordinal);
    }

    [Fact]
    public async Task Deleting_an_exchange_removes_its_bindings_but_not_while_it_is_an_alternate()
    {
        await using var host = await StartAsync();
        await host.DeclareExchangeAsync("alt", ExchangeType.Fanout);
        await host.DeclareExchangeAsync("main", ExchangeType.Direct, alternate: "alt");
        await host.DeclareExchangeAsync("upstream", ExchangeType.Fanout);
        await host.DeclareQueueAsync("q");
        await host.BindQueueAsync("alt", "q", new BindingRule.Fanout());
        await host.BindExchangeAsync("upstream", "alt", new BindingRule.Fanout());

        var refused = await host.ExchangeAsync(c => c.HandleAsync(new DeleteExchange("alt")));
        Assert.Equal(ExchangeErrorCode.InUse, refused.Error.Code);

        Assert.True((await host.ExchangeAsync(c => c.HandleAsync(new DeleteExchange("main")))).IsSuccess);
        Assert.True((await host.ExchangeAsync(c => c.HandleAsync(new DeleteExchange("alt")))).IsSuccess);
        await using var scope = host.Scope();
        Assert.Empty(scope.Db().Bindings);
        Assert.Empty(scope.Db().BindingQueueTargets);
        Assert.Empty(scope.Db().BindingExchangeTargets);
        Assert.Equal(ExchangeErrorCode.Unroutable, (await host.PublishAsync("upstream", "", "x")).Error.Code);
        Assert.Equal(ExchangeErrorCode.ExchangeNotFound, (await host.PublishAsync("alt", "", "x")).Error.Code);
    }

    [Fact]
    public async Task Deleting_a_queue_removes_its_bindings_and_its_topic()
    {
        await using var host = await StartAsync();
        await host.DeclareExchangeAsync("fan", ExchangeType.Fanout);
        await host.DeclareQueueAsync("q");
        await host.BindQueueAsync("fan", "q", new BindingRule.Fanout());
        await host.PublishOkAsync("fan", "", "x");

        var deleted = await host.ExchangeAsync(c => c.HandleAsync(new DeleteQueue("q")));
        var again = await host.ExchangeAsync(c => c.HandleAsync(new DeleteQueue("q")));

        Assert.True(deleted.IsSuccess);
        Assert.Equal(ExchangeErrorCode.QueueNotFound, again.Error.Code);
        Assert.Null(await host.Get<Broker.MessageBroker>().GetTopicAsync("__queue.q"));
        Assert.False(Directory.Exists(Path.Combine(host.DataDirectory, "__queue.q")));
        Assert.Equal(ExchangeErrorCode.Unroutable, (await host.PublishAsync("fan", "", "y")).Error.Code);
        Assert.Null(await host.Get<ExchangeBroker>().OpenQueueReaderAsync("q"));
    }
}
