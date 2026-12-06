using System.Globalization;
using System.Text;
using BenchmarkDotNet.Attributes;
using Crossdock.Messaging.Broker;
using Crossdock.Messaging.Exchanges;
using Crossdock.Messaging.Exchanges.Routing;
using Crossdock.Messaging.Storage;

namespace Crossdock.Messaging.Benchmarks;

/// <summary>
/// Routing throughput per exchange type: publishing 1,000 messages (8-byte key, 100-byte value) through an exchange with 100
/// bindings, one of which matches each message (fanout: all 100 would match, so it has 1 binding). The full path: route,
/// store once in the exchange log, write the pointer.
/// </summary>
[MemoryDiagnoser]
public class ExchangePublishBenchmarks
{
    private const int Messages = 1_000;
    private BenchmarkBroker _broker = null!;
    private PublishToExchange[] _publishes = [];

    /// <summary>The exchange type, by its code (the type enum is internal to the module).</summary>
    [Params("direct", "topic", "headers", "fanout", "consistent-hash")]
    public string ExchangeTypeCode { get; set; } = "direct";

    private ExchangeType Type => ExchangeNames.ParseType(ExchangeTypeCode);

    [GlobalSetup]
    public void Setup() => SetupAsync().GetAwaiter().GetResult();

    private async Task SetupAsync()
    {
        _broker = await BenchmarkBroker.StartAsync();
        var name = ExchangeTypeCode;
        await _broker.ExchangeAsync(c => c.HandleAsync(new DeclareExchange(name, Type, Config: BenchmarkLogs.Config())));
        var bindings = Type == ExchangeType.Fanout ? 1 : 100;
        for (var i = 0; i < bindings; i++)
        {
            var queue = $"{name}-q{i.ToString(CultureInfo.InvariantCulture)}";
            await _broker.ExchangeAsync(c => c.HandleAsync(new DeclareQueue(queue, Config: BenchmarkLogs.Config())));
            BindingRule rule = Type switch
            {
                ExchangeType.Direct => new BindingRule.RoutingKey($"key.{i}"),
                ExchangeType.Topic => new BindingRule.RoutingKey($"region{i}.*.#"),
                ExchangeType.Headers => new BindingRule.Headers(HeaderMatchMode.All, new Dictionary<string, string> { ["route"] = i.ToString(CultureInfo.InvariantCulture) }),
                ExchangeType.Fanout => new BindingRule.Fanout(),
                _ => new BindingRule.Weight(10),
            };
            await _broker.ExchangeAsync(c => c.HandleAsync(new Bind(name, new BindingDestination.ToQueue(queue), rule)));
        }

        var random = new Random(158);
        _publishes = [.. Enumerable.Range(0, Messages).Select(m =>
        {
            var target = random.Next(100);
            var routingKey = Type switch
            {
                ExchangeType.Direct => $"key.{target}",
                ExchangeType.Topic => $"region{target}.orders.created",
                _ => $"order-{m}",
            };
            var key = new byte[BenchmarkLogs.KeyBytes];
            var value = new byte[BenchmarkLogs.ValueBytes];
            random.NextBytes(key);
            random.NextBytes(value);
            IReadOnlyList<RecordHeader> headers = Type == ExchangeType.Headers
                ? [new RecordHeader("route", Encoding.UTF8.GetBytes(target.ToString(CultureInfo.InvariantCulture)))]
                : [];
            return new PublishToExchange(name, routingKey, new AppendRecord(key, value, Headers: headers));
        })];
    }

    [Benchmark]
    public async Task<long> Publish1kMessages()
    {
        long last = 0;
        foreach (var publish in _publishes)
            last = (await _broker.Exchanges.PublishAsync(publish)).Value.ExchangeOffset;
        return last;
    }

    [GlobalCleanup]
    public void Cleanup() => _broker.DisposeAsync().AsTask().GetAwaiter().GetResult();
}

/// <summary>A topic exchange with 10,000 bindings: one lookup through the trie against a naive scan of every pattern.</summary>
[MemoryDiagnoser]
public class TopicTrieBenchmarks
{
    private readonly TopicTrie<int> _trie = new();
    private readonly List<string> _patterns = [];
    private string[] _keys = [];
    private int _next;

    [GlobalSetup]
    public void Setup()
    {
        var random = new Random(158);
        for (var i = 0; i < 10_000; i++)
        {
            var pattern = $"region{random.Next(50)}.{(random.Next(4) == 0 ? "*" : "type" + random.Next(100))}.{(random.Next(5) == 0 ? "#" : "item" + random.Next(20))}";
            _patterns.Add(pattern);
            _trie.Add(pattern, i);
        }

        _keys = [.. Enumerable.Range(0, 1024).Select(_ => $"region{random.Next(50)}.type{random.Next(100)}.item{random.Next(20)}")];
    }

    [Benchmark(Baseline = true)]
    public int NaiveScan()
    {
        var key = _keys[_next++ & 1023];
        var matches = 0;
        foreach (var pattern in _patterns)
        {
            if (TopicMatcher.Matches(pattern, key))
                matches++;
        }

        return matches;
    }

    [Benchmark]
    public int TrieLookup()
    {
        var key = _keys[_next++ & 1023];
        var matches = new List<int>();
        _trie.Match(key, matches);
        return matches.Count;
    }
}

/// <summary>
/// Fan-out cost: one 1 KiB message to N queues, stored once (one copy in the exchange log, N 25-byte pointers) against
/// copying the message into each queue's topic. 200 messages per operation.
/// </summary>
[MemoryDiagnoser]
public class FanOutBenchmarks
{
    private const int Messages = 200;
    private BenchmarkBroker _broker = null!;
    private TopicLog[] _copies = [];
    private AppendRecord _message = null!;

    [Params(1, 5, 20)]
    public int Queues { get; set; }

    [GlobalSetup]
    public void Setup() => SetupAsync().GetAwaiter().GetResult();

    private async Task SetupAsync()
    {
        _broker = await BenchmarkBroker.StartAsync();
        await _broker.ExchangeAsync(c => c.HandleAsync(new DeclareExchange("fan", ExchangeType.Fanout, Config: BenchmarkLogs.Config())));
        var copies = new List<TopicLog>();
        for (var i = 0; i < Queues; i++)
        {
            var queue = "fan-q" + i.ToString(CultureInfo.InvariantCulture);
            await _broker.ExchangeAsync(c => c.HandleAsync(new DeclareQueue(queue, Config: BenchmarkLogs.Config())));
            await _broker.ExchangeAsync(c => c.HandleAsync(new Bind("fan", new BindingDestination.ToQueue(queue), new BindingRule.Fanout())));
            copies.Add(await _broker.CreateTopicAsync("copy-" + i.ToString(CultureInfo.InvariantCulture), 1, 256 * 1024 * 1024));
        }

        _copies = [.. copies];
        var value = new byte[1024];
        new Random(158).NextBytes(value);
        _message = new AppendRecord(Encoding.UTF8.GetBytes("order-42"), value);
    }

    [Benchmark(Baseline = true)]
    public async Task<int> CopyToEachQueue()
    {
        var n = 0;
        for (var m = 0; m < Messages; m++)
        {
            foreach (var copy in _copies)
                n += (await copy.PublishAsync([_message])).Value.Positions.Count;
        }

        return n;
    }

    [Benchmark]
    public async Task<int> StoreOnce()
    {
        var n = 0;
        for (var m = 0; m < Messages; m++)
            n += (await _broker.Exchanges.PublishAsync(new PublishToExchange("fan", "", _message))).Value.Queues.Count;
        return n;
    }

    [GlobalCleanup]
    public void Cleanup() => _broker.DisposeAsync().AsTask().GetAwaiter().GetResult();
}

/// <summary>
/// Bytes on disk per fanned-out message, store-once against copies (run with the <c>store-once-bytes</c> argument).
/// Prints a table and writes it to BenchmarkDotNet.Artifacts/results/StoreOnceBytes-report-github.md.
/// </summary>
internal static class StoreOnceBytes
{
    public static async Task RunAsync()
    {
        var lines = new List<string>
        {
            "| Queues | Value bytes | Store once: exchange log | Store once: pointers | Store once total | Copies total | Saved |",
            "| --: | --: | --: | --: | --: | --: | --: |",
        };
        foreach (var valueBytes in new[] { 100, 1024, 10 * 1024 })
        {
            foreach (var queues in new[] { 1, 5, 20 })
            {
                await using var broker = await BenchmarkBroker.StartAsync();
                var exchange = $"fan-{valueBytes}-{queues}";
                await broker.ExchangeAsync(c => c.HandleAsync(new DeclareExchange(exchange, ExchangeType.Fanout, Config: BenchmarkLogs.Config())));
                var copies = new List<TopicLog>();
                for (var i = 0; i < queues; i++)
                {
                    var queue = $"{exchange}-q{i}";
                    await broker.ExchangeAsync(c => c.HandleAsync(new DeclareQueue(queue, Config: BenchmarkLogs.Config())));
                    await broker.ExchangeAsync(c => c.HandleAsync(new Bind(exchange, new BindingDestination.ToQueue(queue), new BindingRule.Fanout())));
                    copies.Add(await broker.CreateTopicAsync($"{exchange}-copy{i}", 1));
                }

                var message = new AppendRecord(Encoding.UTF8.GetBytes("order-42"), new byte[valueBytes]);
                const int Messages = 1_000;
                for (var m = 0; m < Messages; m++)
                {
                    await broker.Exchanges.PublishAsync(new PublishToExchange(exchange, "orders.created", message));
                    foreach (var copy in copies)
                        await copy.PublishAsync([message]);
                }

                var exchangeBytes = Size(await broker.Broker.GetTopicAsync(ExchangeNames.ExchangeTopic(exchange)));
                long pointerBytes = 0;
                for (var i = 0; i < queues; i++)
                    pointerBytes += Size(await broker.Broker.GetTopicAsync(ExchangeNames.QueueTopic($"{exchange}-q{i}")));
                var copyBytes = copies.Sum(Size);
                var storeOnce = exchangeBytes + pointerBytes;
                lines.Add(string.Create(CultureInfo.InvariantCulture,
                    $"| {queues} | {valueBytes:N0} | {exchangeBytes / Messages:N0} | {pointerBytes / Messages:N0} | {storeOnce / Messages:N0} | {copyBytes / Messages:N0} | {Percent(1 - ((double)storeOnce / copyBytes))} |"));
            }
        }

        lines.Insert(0, "Bytes on disk per message (1,000 messages; batch overhead included; one message per batch).");
        lines.Insert(1, "");
        foreach (var line in lines)
            Console.WriteLine(line);
        var results = Path.Combine("BenchmarkDotNet.Artifacts", "results");
        Directory.CreateDirectory(results);
        await File.WriteAllLinesAsync(Path.Combine(results, "StoreOnceBytes-report-github.md"), lines);
    }

    private static long Size(TopicLog? topic) => topic?.Handles.Sum(h => h.Log?.Size ?? 0) ?? 0;

    private static string Percent(double fraction) => (fraction * 100).ToString("N0", CultureInfo.InvariantCulture) + "%";
}
