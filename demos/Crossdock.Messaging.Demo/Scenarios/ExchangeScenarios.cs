using System.Globalization;
using System.Text;
using Crossdock.Messaging.Exchanges;
using Crossdock.Messaging.Exchanges.StoreOnce;
using Crossdock.Messaging.Storage;
using static Crossdock.Messaging.Demo.Narrator;

namespace Crossdock.Messaging.Demo.Scenarios;

/// <summary>What the exchange-types scenario found: routes that differed from the expected ones, and the hash shares.</summary>
internal sealed record ExchangeTypesOutcome(int Publishes, int Mismatches, IReadOnlyList<double> HashShares, bool SameKeySameQueue);

/// <summary>What the runtime-binding scenario found.</summary>
internal sealed record RuntimeBindingOutcome(int Published, int PublishedAfterBind, int BillingCount, int AuditCount, int AuditMissing);

/// <summary>What the store-once scenario found: bytes on disk.</summary>
internal sealed record StoreOnceOutcome(int Messages, int Queues, long ExchangeLogBytes, long PointerBytes, long CopyBytes, int PointerValueBytes, bool EveryQueueResolves);

/// <summary>What the replay scenario found.</summary>
internal sealed record ReplayOutcome(IReadOnlyList<string> FirstRead, IReadOnlyList<string> Replay, IReadOnlyList<string> AfterRestart);

/// <summary>What the unroutable scenario found.</summary>
internal sealed record UnroutableOutcome(bool NoMatchRefused, bool NothingStored, bool AlternateCaught, bool DefaultExchangeRefused, bool DefaultExchangeDelivered);

/// <summary>What the exchange-to-exchange scenario found.</summary>
internal sealed record ExchangeTreeOutcome(int Mismatches, bool CycleRefused, string CycleMessage, int OrderEntryCopies);

/// <summary>Shared helpers of the MSG 3 scenarios.</summary>
internal static class ExchangeDemo
{
    public static LogConfig Config { get; } = new() { SegmentBytes = 1024 * 1024 };

    public static AppendRecord Message(string value, string? key = null, params (string Name, string Value)[] headers) => new(
        key is null ? null : Encoding.UTF8.GetBytes(key),
        Encoding.UTF8.GetBytes(value),
        Headers: [.. headers.Select(h => new RecordHeader(h.Name, Encoding.UTF8.GetBytes(h.Value)))]);

    public static Task<Contracts.Result<Routed, ExchangeError>> PublishAsync(
        DemoBroker broker, string exchange, string routingKey, string value, string? key = null, params (string Name, string Value)[] headers) =>
        broker.ExchangeAsync(c => c.HandleAsync(new PublishToExchange(exchange, routingKey, Message(value, key, headers))));

    public static Task<ExchangeDefinition> DeclareAsync(DemoBroker broker, string name, ExchangeType type, string? alternate = null) =>
        broker.ExchangeOkAsync(c => c.HandleAsync(new DeclareExchange(name, type, alternate, Config: Config)));

    public static Task<QueueDefinition> QueueAsync(DemoBroker broker, string name) =>
        broker.ExchangeOkAsync(c => c.HandleAsync(new DeclareQueue(name, Config: Config)));

    public static Task<BindingInfo> BindAsync(DemoBroker broker, string exchange, string queue, BindingRule rule) =>
        broker.ExchangeOkAsync(c => c.HandleAsync(new Bind(exchange, new BindingDestination.ToQueue(queue), rule)));

    public static Task<BindingInfo> BindExchangeAsync(DemoBroker broker, string source, string destination, BindingRule rule) =>
        broker.ExchangeOkAsync(c => c.HandleAsync(new Bind(source, new BindingDestination.ToExchange(destination), rule)));

    /// <summary>Every message in a queue, read by a new reader from the start, pointers resolved.</summary>
    public static async Task<List<QueueMessage>> ReadAsync(DemoBroker broker, string queue)
    {
        var reader = await broker.Exchanges.OpenQueueReaderAsync(queue) ?? throw new InvalidOperationException($"No queue {queue}.");
        var messages = new List<QueueMessage>();
        while (reader.Poll() is { Count: > 0 } batch)
            messages.AddRange(batch);
        return messages;
    }

    public static string Text(byte[]? bytes) => bytes is null ? "<null>" : Encoding.UTF8.GetString(bytes);

    public static string Queues(Routed routed) => string.Join(", ", routed.Queues.Select(q => q.Queue).Order(StringComparer.Ordinal));

    /// <summary>
    /// The bytes of a topic's records in its segment files (the active segment's file is preallocated on disk, so its length
    /// is not the data in it).
    /// </summary>
    public static async Task<long> LogBytesAsync(DemoBroker broker, string topic) =>
        (await broker.Broker.GetTopicAsync(topic))?.Handles.Sum(h => h.Log?.Size ?? 0) ?? 0;

    public static string F1(double value) => value.ToString("F1", CultureInfo.InvariantCulture);

    public static string Num(int value) => value.ToString(CultureInfo.InvariantCulture);

    public static string Num(long value) => value.ToString(CultureInfo.InvariantCulture);

    public static void Report(Narrator narrator, bool ok, string text)
    {
        if (ok)
            narrator.Good(text);
        else
            narrator.Bad(text);
    }
}

/// <summary>
/// The five exchange types side by side: each message, its routing key or headers, and the queues it reached. Then 4,000
/// keys through a consistent-hash exchange with weights 100, 100 and 200.
/// </summary>
internal sealed class ExchangeTypesScenario(Narrator narrator, string directory)
{
    private sealed record Case(string Exchange, string RoutingKey, (string Name, string Value)[] Headers, string Expected);

    public int HashKeys { get; init; } = 4_000;

    public async Task<ExchangeTypesOutcome> RunAsync()
    {
        narrator.Title("Crossdock MSG 3: the five exchange types");
        await using var broker = await DemoBroker.StartAsync(directory);

        narrator.Step("Declare one exchange of each type, and queues bound to them.");
        await ExchangeDemo.DeclareAsync(broker, "edi.direct", ExchangeType.Direct);
        await ExchangeDemo.DeclareAsync(broker, "edi.topic", ExchangeType.Topic);
        await ExchangeDemo.DeclareAsync(broker, "edi.headers", ExchangeType.Headers);
        await ExchangeDemo.DeclareAsync(broker, "edi.fanout", ExchangeType.Fanout);
        await ExchangeDemo.DeclareAsync(broker, "edi.hash", ExchangeType.ConsistentHash);
        var bindings = new (string Exchange, string Type, string Queue, BindingRule Rule, string Shown)[]
        {
            ("edi.direct", "direct", "orders-850", new BindingRule.RoutingKey("850"), "key = 850"),
            ("edi.direct", "direct", "asn-856", new BindingRule.RoutingKey("856"), "key = 856"),
            ("edi.topic", "topic", "us-orders", new BindingRule.RoutingKey("us.*.850"), "us.*.850"),
            ("edi.topic", "topic", "all-850", new BindingRule.RoutingKey("#.850"), "#.850"),
            ("edi.topic", "topic", "us-all", new BindingRule.RoutingKey("us.#"), "us.#"),
            ("edi.headers", "headers", "x12-any", new BindingRule.Headers(HeaderMatchMode.Any, Args(("format", "x12"), ("priority", "high"))), "any of format=x12, priority=high"),
            ("edi.headers", "headers", "x12-urgent", new BindingRule.Headers(HeaderMatchMode.All, Args(("format", "x12"), ("priority", "high"))), "all of format=x12, priority=high"),
            ("edi.fanout", "fanout", "archive", new BindingRule.Fanout(), "(every message)"),
            ("edi.fanout", "fanout", "analytics", new BindingRule.Fanout(), "(every message)"),
            ("edi.fanout", "fanout", "monitoring", new BindingRule.Fanout(), "(every message)"),
            ("edi.hash", "consistent-hash", "shard-a", new BindingRule.Weight(100), "weight 100 (ring points)"),
            ("edi.hash", "consistent-hash", "shard-b", new BindingRule.Weight(100), "weight 100"),
            ("edi.hash", "consistent-hash", "shard-c", new BindingRule.Weight(200), "weight 200"),
        };
        narrator.DataHeader($"{"exchange",-12} {"type",-16} {"queue",-11} binding");
        foreach (var (exchange, type, queue, rule, shown) in bindings)
        {
            await ExchangeDemo.QueueAsync(broker, queue);
            await ExchangeDemo.BindAsync(broker, exchange, queue, rule);
            narrator.Data($"{exchange,-12} {type,-16} {queue,-11} {shown}");
        }

        narrator.Pause(1500);
        narrator.Step("Publish messages and see which queues each one reached.");
        var cases = new Case[]
        {
            new("edi.direct", "850", [], "orders-850"),
            new("edi.direct", "856", [], "asn-856"),
            new("edi.direct", "85", [], ""),
            new("edi.topic", "us.east.850", [], "all-850, us-all, us-orders"),
            new("edi.topic", "eu.west.850", [], "all-850"),
            new("edi.topic", "850", [], "all-850"),
            new("edi.topic", "us", [], "us-all"),
            new("edi.topic", "us.east.810", [], "us-all"),
            new("edi.headers", "", [("format", "x12")], "x12-any"),
            new("edi.headers", "", [("format", "x12"), ("priority", "high")], "x12-any, x12-urgent"),
            new("edi.headers", "", [("format", "edifact")], ""),
            new("edi.fanout", "anything", [], "analytics, archive, monitoring"),
        };
        narrator.DataHeader($"{"exchange",-12} {"routing key or headers",-34} queues reached");
        var mismatches = 0;
        foreach (var c in cases)
        {
            var result = await ExchangeDemo.PublishAsync(broker, c.Exchange, c.RoutingKey, "PO-1001", null, c.Headers);
            var reached = result.IsSuccess ? ExchangeDemo.Queues(result.Value) : "";
            var shown = c.Headers.Length > 0 ? string.Join(", ", c.Headers.Select(h => $"{h.Name}={h.Value}")) : $"\"{c.RoutingKey}\"";
            var ok = reached == c.Expected;
            if (!ok)
                mismatches++;
            var text = result.IsSuccess ? narrator.Green(reached) : narrator.Yellow($"none ({result.Error.Code})");
            narrator.Data($"{c.Exchange,-12} {shown,-34} {text}{(ok ? "" : narrator.Red("  expected " + c.Expected))}");
            narrator.Pause(250);
        }

        narrator.Note("Topic words: * is exactly one word, # is zero or more. \"us\" matches us.# because # can be zero words.");

        narrator.Step($"Publish {N(HashKeys)} order keys through the consistent-hash exchange (weights 100 : 100 : 200).");
        var counts = new Dictionary<string, int>(StringComparer.Ordinal);
        var firstQueue = new Dictionary<string, string>(StringComparer.Ordinal);
        for (var i = 0; i < HashKeys; i++)
        {
            var routingKey = "PO-" + i.ToString("D5", CultureInfo.InvariantCulture);
            var routed = await ExchangeDemo.PublishAsync(broker, "edi.hash", routingKey, routingKey);
            var queue = routed.Value.Queues.Single().Queue;
            counts[queue] = counts.GetValueOrDefault(queue) + 1;
            firstQueue[routingKey] = queue;
            if (i % 250 == 0)
                narrator.Progress($"{N(i)} published");
        }

        narrator.Progress($"{N(HashKeys)} published");
        narrator.EndProgress();
        var shares = new List<double>();
        foreach (var queue in new[] { "shard-a", "shard-b", "shard-c" })
        {
            var share = counts.GetValueOrDefault(queue) / (double)HashKeys;
            shares.Add(share);
            narrator.Data($"{queue}  {N(counts.GetValueOrDefault(queue)),5} keys  {ExchangeDemo.F1(share * 100),5}%  {new string('#', (int)Math.Round(share * 60))}");
        }

        var sameKeySameQueue = true;
        for (var i = 0; i < 50; i++)
        {
            var routingKey = "PO-" + i.ToString("D5", CultureInfo.InvariantCulture);
            var again = await ExchangeDemo.PublishAsync(broker, "edi.hash", routingKey, "again");
            sameKeySameQueue &= again.Value.Queues.Single().Queue == firstQueue[routingKey];
        }

        narrator.Say($"Published again, keys PO-00000 to PO-00049 land on the same queue as the first time: {sameKeySameQueue}.");

        ExchangeDemo.Report(narrator, mismatches == 0 && sameKeySameQueue,
            mismatches == 0 ? $"{cases.Length} messages, each routed to exactly the queues its exchange type says" : $"{mismatches} messages went to the wrong queues");
        return new ExchangeTypesOutcome(cases.Length, mismatches, shares, sameKeySameQueue);
    }

    private static Dictionary<string, string> Args(params (string Name, string Value)[] args) =>
        args.ToDictionary(a => a.Name, a => a.Value, StringComparer.Ordinal);
}

/// <summary>
/// A binding added while a producer publishes: no restart, and every message published after the bind returned reaches the
/// new queue.
/// </summary>
internal sealed class RuntimeBindingScenario(Narrator narrator, string directory)
{
    public int Messages { get; init; } = 600;

    public async Task<RuntimeBindingOutcome> RunAsync()
    {
        narrator.Title("Crossdock MSG 3: binding a queue at runtime");
        await using var broker = await DemoBroker.StartAsync(directory);
        await ExchangeDemo.DeclareAsync(broker, "orders", ExchangeType.Topic);
        await ExchangeDemo.QueueAsync(broker, "billing");
        await ExchangeDemo.QueueAsync(broker, "audit");
        await ExchangeDemo.BindAsync(broker, "orders", "billing", new BindingRule.RoutingKey("order.#"));

        narrator.Step("A producer publishes order events to the topic exchange \"orders\", bound to queue \"billing\" (order.#).");
        var bound = 0;
        var published = 0;
        var afterBind = new List<string>();
        var producer = Task.Run(async () =>
        {
            // At least Messages, and at least a third of them after the bind (however fast this machine publishes).
            for (var i = 0; i < Messages || afterBind.Count < Messages / 3; i++)
            {
                var boundBefore = Volatile.Read(ref bound) == 1;
                var value = "order-" + i.ToString("D4", CultureInfo.InvariantCulture);
                var result = await ExchangeDemo.PublishAsync(broker, "orders", "order.created", value);
                if (result.IsFailure)
                    throw new InvalidOperationException(result.Error.Message);
                Interlocked.Increment(ref published);
                if (boundBefore)
                    afterBind.Add(value);
                if (narrator.Pace > 0)
                    await Task.Delay(TimeSpan.FromMilliseconds(8 * narrator.Pace));
            }
        });

        while (Volatile.Read(ref published) < Messages / 3 && !producer.IsCompleted)
        {
            narrator.Progress($"published {N(Volatile.Read(ref published))}");
            await Task.Delay(20);
        }

        narrator.ClearProgress();
        narrator.Step("While it runs, bind queue \"audit\" to the same exchange (order.*). No restart, no pause.");
        var binding = await ExchangeDemo.BindAsync(broker, "orders", "audit", new BindingRule.RoutingKey("order.*"));
        Volatile.Write(ref bound, 1);
        narrator.Say($"Bind returned after {N(Volatile.Read(ref published))} messages; binding {binding.Id.ToString()[..8]} is in the metadata tables.");
        while (!producer.IsCompleted)
        {
            narrator.Progress($"published {N(Volatile.Read(ref published))}");
            await Task.Delay(20);
        }

        await producer;
        var total = Volatile.Read(ref published);
        narrator.Progress($"published {N(total)}");
        narrator.EndProgress();

        narrator.Step("Read both queues.");
        var billing = await ExchangeDemo.ReadAsync(broker, "billing");
        var audit = await ExchangeDemo.ReadAsync(broker, "audit");
        var auditValues = audit.Select(m => ExchangeDemo.Text(m.Message.Value)).ToHashSet(StringComparer.Ordinal);
        var missing = afterBind.Count(v => !auditValues.Contains(v));
        var firstAudit = audit.Count > 0 ? ExchangeDemo.Text(audit[0].Message.Value) : "(none)";
        narrator.Data($"billing  {N(billing.Count),5} messages  order-0000 to order-{(total - 1).ToString("D4", CultureInfo.InvariantCulture)}");
        narrator.Data($"audit    {N(audit.Count),5} messages  from {firstAudit}, the first routed once the binding existed");
        narrator.Data($"published after bind returned: {N(afterBind.Count)}; missing from audit: {N(missing)}");
        ExchangeDemo.Report(narrator, missing == 0 && billing.Count == total,
            $"every one of the {N(afterBind.Count)} messages published after the bind returned reached audit");
        narrator.Note("A new binding routes new messages; it does not copy older ones into the queue (as in RabbitMQ).");
        return new RuntimeBindingOutcome(total, afterBind.Count, billing.Count, audit.Count, missing);
    }
}

/// <summary>
/// Store once: a message fanned out to five queues is stored once in the exchange log; each queue holds a 25-byte pointer.
/// The bytes on disk against copying the message into five topics.
/// </summary>
internal sealed class StoreOnceScenario(Narrator narrator, string directory)
{
    public const int Queues = 5;

    public int Messages { get; init; } = 1_000;

    public async Task<StoreOnceOutcome> RunAsync()
    {
        narrator.Title("Crossdock MSG 3: store once, fan out by pointer");
        await using var broker = await DemoBroker.StartAsync(directory);
        await ExchangeDemo.DeclareAsync(broker, "edi.in", ExchangeType.Fanout);
        var copies = new List<Broker.TopicLog>();
        for (var i = 0; i < Queues; i++)
        {
            var queue = "consumer-" + ExchangeDemo.Num(i);
            await ExchangeDemo.QueueAsync(broker, queue);
            await ExchangeDemo.BindAsync(broker, "edi.in", queue, new BindingRule.Fanout());
            copies.Add(await broker.CreateTopicAsync("copy-" + ExchangeDemo.Num(i), 1, 1024 * 1024));
        }

        narrator.Step($"Fan out {N(Messages)} purchase orders of 1 KiB to {Queues} queues; for comparison, copy them into {Queues} plain topics.");
        var value = new byte[1024];
        new Random(158).NextBytes(value);
        for (var m = 0; m < Messages; m++)
        {
            var message = new AppendRecord(Encoding.UTF8.GetBytes("PO-" + m.ToString("D5", CultureInfo.InvariantCulture)), value);
            await broker.ExchangeOkAsync(c => c.HandleAsync(new PublishToExchange("edi.in", "850", message)));
            foreach (var copy in copies)
                await copy.PublishAsync([message]);
            if (m % 100 == 0)
                narrator.Progress($"{N(m)} published");
        }

        narrator.Progress($"{N(Messages)} published");
        narrator.EndProgress();

        narrator.Step("One delivery in the exchange log: one batch of three records, written in one append (the commit point).");
        var exchangeTopic = await broker.Broker.GetTopicAsync(ExchangeNames.ExchangeTopic("edi.in"));
        var records = exchangeTopic!.Handles.Single().Log!.Read(0, 1).Value.Records;
        narrator.DataHeader("offset  record        attributes  content");
        foreach (var record in records.Take(3))
        {
            var (kind, shown) = record.Attributes switch
            {
                RecordAttributes.RoutingKey => ("routing key", $"\"{ExchangeDemo.Text(record.Value)}\""),
                RecordAttributes.Manifest => ("manifest", $"{DeliveryBatch.DecodeManifest(record.Value!).Count} destination queue ids, {N(record.Value!.Length)} bytes"),
                _ => ("message", $"key {ExchangeDemo.Text(record.Key)}, value {N(record.Value!.Length)} bytes"),
            };
            narrator.Data($"{record.Offset,6}  {kind,-12}  {record.Attributes,10}  {shown}");
        }

        narrator.Step("What each queue holds: a 25-byte pointer, not the message.");
        var queueReader = await broker.Broker.OpenReaderAsync(ExchangeNames.QueueTopic("consumer-0"));
        var pointer = queueReader!.Poll(1)[0].Record;
        var bytes = pointer.Value!;
        var position = PointerRecord.Decode(bytes);
        narrator.Data($"queue consumer-0, offset {pointer.Offset}: key {ExchangeDemo.Text(pointer.Key)}, batch attributes 0x{((ushort)pointer.BatchAttributes).ToString("X4", CultureInfo.InvariantCulture)} (pointer batch)");
        narrator.Data($"value, {bytes.Length} bytes: {narrator.Cyan(Convert.ToHexString(bytes, 0, 1))} {narrator.Yellow(Convert.ToHexString(bytes, 1, 16))} {narrator.Green(Convert.ToHexString(bytes, 17, 8))}");
        narrator.Data($"  = {narrator.Cyan("version 1")} + {narrator.Yellow($"exchange log partition {position.PartitionId}")} + {narrator.Green($"offset {position.Offset}")}");
        narrator.Say("A reader of the queue follows the pointer and gets the original message: key, value, headers and timestamp.");

        narrator.Step("Bytes written to the segment files.");
        var exchangeBytes = await ExchangeDemo.LogBytesAsync(broker, ExchangeNames.ExchangeTopic("edi.in"));
        long pointerBytes = 0;
        long copyBytes = 0;
        for (var i = 0; i < Queues; i++)
        {
            pointerBytes += await ExchangeDemo.LogBytesAsync(broker, ExchangeNames.QueueTopic("consumer-" + ExchangeDemo.Num(i)));
            copyBytes += await ExchangeDemo.LogBytesAsync(broker, "copy-" + ExchangeDemo.Num(i));
        }

        var storeOnce = exchangeBytes + pointerBytes;
        narrator.DataHeader($"{"",-36} {"bytes",12} {"per message",12}");
        narrator.Data($"{"exchange log (each message once)",-36} {N(exchangeBytes),12} {N(exchangeBytes / Messages),12}");
        narrator.Data($"{$"{Queues} queues (pointers)",-36} {N(pointerBytes),12} {N(pointerBytes / Messages),12}");
        narrator.Data(narrator.Bold($"{"store once, total",-36} {N(storeOnce),12} {N(storeOnce / Messages),12}"));
        narrator.Data($"{$"{Queues} copies (one per topic)",-36} {N(copyBytes),12} {N(copyBytes / Messages),12}");

        var everyQueueResolves = true;
        for (var i = 0; i < Queues; i++)
        {
            var messages = await ExchangeDemo.ReadAsync(broker, "consumer-" + ExchangeDemo.Num(i));
            everyQueueResolves &= messages.Count == Messages && messages.All(msg => msg.Message.Value!.AsSpan().SequenceEqual(value));
        }

        var saved = 1 - ((double)storeOnce / copyBytes);
        ExchangeDemo.Report(narrator, everyQueueResolves && storeOnce < copyBytes,
            $"every queue reads back all {N(Messages)} messages; store once uses {ExchangeDemo.F1(saved * 100)}% less disk than {Queues} copies");
        return new StoreOnceOutcome(Messages, Queues, exchangeBytes, pointerBytes, copyBytes, bytes.Length, everyQueueResolves);
    }
}

/// <summary>Replay: a queue is a log, so a new reader reads it again from offset 0, before and after a restart.</summary>
internal sealed class ReplayScenario(Narrator narrator, string directory)
{
    public async Task<ReplayOutcome> RunAsync()
    {
        narrator.Title("Crossdock MSG 3: replay a queue");
        List<string> firstRead;
        List<string> replay;
        await using (var broker = await DemoBroker.StartAsync(directory))
        {
            await ExchangeDemo.DeclareAsync(broker, "invoices", ExchangeType.Direct);
            await ExchangeDemo.QueueAsync(broker, "receivables");
            await ExchangeDemo.BindAsync(broker, "invoices", "receivables", new BindingRule.RoutingKey("810"));

            narrator.Step("Publish 8 invoices (EDI 810) to the direct exchange \"invoices\".");
            for (var i = 1; i <= 8; i++)
            {
                var value = $"INV-{i.ToString("D4", CultureInfo.InvariantCulture)} total {(i * 125.5).ToString("F2", CultureInfo.InvariantCulture)}";
                await ExchangeDemo.PublishAsync(broker, "invoices", "810", value, "customer-" + ExchangeDemo.Num(i % 3));
            }

            narrator.Step("A consumer reads the queue.");
            firstRead = Show(await ExchangeDemo.ReadAsync(broker, "receivables"));

            narrator.Step("Replay: a new reader starts again at offset 0. Reading removed nothing.");
            replay = Show(await ExchangeDemo.ReadAsync(broker, "receivables"));
        }

        narrator.Step("Stop the broker, start it again on the same directory, and replay once more.");
        await using var restarted = await DemoBroker.StartAsync(directory);
        var afterRestart = Show(await ExchangeDemo.ReadAsync(restarted, "receivables"));

        ExchangeDemo.Report(narrator, firstRead.Count == 8 && firstRead.SequenceEqual(replay) && replay.SequenceEqual(afterRestart),
            "the same 8 messages, at the same offsets, in the same order, three times");
        return new ReplayOutcome(firstRead, replay, afterRestart);
    }

    private List<string> Show(List<QueueMessage> messages)
    {
        var lines = new List<string>();
        foreach (var m in messages)
        {
            var line = $"offset {m.Offset}  key {ExchangeDemo.Text(m.Message.Key),-10}  {ExchangeDemo.Text(m.Message.Value)}  (exchange log offset {m.Source?.Offset})";
            lines.Add(line);
            narrator.Data(line);
        }

        narrator.Pause(800);
        return lines;
    }
}

/// <summary>Unroutable messages: refused with a typed error and not stored, caught by an alternate exchange, and the default exchange.</summary>
internal sealed class UnroutableScenario(Narrator narrator, string directory)
{
    public async Task<UnroutableOutcome> RunAsync()
    {
        narrator.Title("Crossdock MSG 3: unroutable messages");
        await using var broker = await DemoBroker.StartAsync(directory);
        await ExchangeDemo.DeclareAsync(broker, "orders", ExchangeType.Direct);
        await ExchangeDemo.QueueAsync(broker, "order-entry");
        await ExchangeDemo.BindAsync(broker, "orders", "order-entry", new BindingRule.RoutingKey("850"));

        narrator.Step("Case 1: no binding matches, and the exchange has no alternate.");
        var log = (await broker.Broker.GetTopicAsync(ExchangeNames.ExchangeTopic("orders")))!.Handles.Single().Log!;
        var endBefore = log.LogEndOffset;
        var refused = await ExchangeDemo.PublishAsync(broker, "orders", "999", "PO with an unknown document type");
        var endAfter = log.LogEndOffset;
        narrator.Data($"publish to \"orders\", routing key \"999\" -> {narrator.Red(refused.IsFailure ? refused.Error.Code.ToString() : "routed")}");
        if (refused.IsFailure)
            narrator.Data(narrator.Dim(refused.Error.Message));
        narrator.Data($"exchange log end offset: before {endBefore}, after {endAfter}");
        var noMatchRefused = refused.IsFailure && refused.Error.Code == ExchangeErrorCode.Unroutable;
        var nothingStored = endBefore == endAfter;
        ExchangeDemo.Report(narrator, noMatchRefused && nothingStored, "the producer gets a typed Unroutable error, and nothing is stored");

        narrator.Step("Case 2: the exchange has an alternate exchange, which catches what no binding matched.");
        await ExchangeDemo.DeclareAsync(broker, "unrouted", ExchangeType.Fanout);
        await ExchangeDemo.QueueAsync(broker, "dead-letters");
        await ExchangeDemo.BindAsync(broker, "unrouted", "dead-letters", new BindingRule.Fanout());
        await ExchangeDemo.DeclareAsync(broker, "orders-safe", ExchangeType.Direct, alternate: "unrouted");
        await ExchangeDemo.BindAsync(broker, "orders-safe", "order-entry", new BindingRule.RoutingKey("850"));
        var normal = await ExchangeDemo.PublishAsync(broker, "orders-safe", "850", "PO-2001");
        var caught = await ExchangeDemo.PublishAsync(broker, "orders-safe", "999", "PO with an unknown document type");
        narrator.Data($"\"orders-safe\" (alternate \"unrouted\"), key \"850\" -> {narrator.Green(ExchangeDemo.Queues(normal.Value))}");
        narrator.Data($"\"orders-safe\" (alternate \"unrouted\"), key \"999\" -> {narrator.Yellow(ExchangeDemo.Queues(caught.Value))}, via alternate: {caught.Value.ViaAlternate}");
        var alternateCaught = caught.IsSuccess && caught.Value.ViaAlternate && ExchangeDemo.Queues(caught.Value) == "dead-letters";
        ExchangeDemo.Report(narrator, alternateCaught, "the unmatched message went to the alternate exchange's queue");

        narrator.Step("Case 3: the default exchange (\"\") routes to the queue named by the routing key.");
        var delivered = await ExchangeDemo.PublishAsync(broker, "", "dead-letters", "retry later");
        var missing = await ExchangeDemo.PublishAsync(broker, "", "no-such-queue", "lost?");
        narrator.Data($"default exchange, key \"dead-letters\"  -> {narrator.Green(delivered.IsSuccess ? ExchangeDemo.Queues(delivered.Value) : delivered.Error.Code.ToString())}");
        narrator.Data($"default exchange, key \"no-such-queue\" -> {narrator.Red(missing.IsFailure ? missing.Error.Code.ToString() : "routed")}");
        var defaultDelivered = delivered.IsSuccess && ExchangeDemo.Queues(delivered.Value) == "dead-letters";
        var defaultRefused = missing.IsFailure && missing.Error.Code == ExchangeErrorCode.Unroutable;
        ExchangeDemo.Report(narrator, defaultDelivered && defaultRefused, "the default exchange delivers by queue name, and refuses a name with no queue");

        return new UnroutableOutcome(noMatchRefused, nothingStored, alternateCaught, defaultRefused, defaultDelivered);
    }
}

/// <summary>Exchange-to-exchange bindings: a routing tree, a queue reached by two paths gets the message once, and a cycle is refused.</summary>
internal sealed class ExchangeTreeScenario(Narrator narrator, string directory)
{
    public async Task<ExchangeTreeOutcome> RunAsync()
    {
        narrator.Title("Crossdock MSG 3: exchange-to-exchange routing");
        await using var broker = await DemoBroker.StartAsync(directory);
        narrator.Step("Build a routing tree: an inbound topic exchange feeds a fanout and a direct exchange.");
        await ExchangeDemo.DeclareAsync(broker, "edi", ExchangeType.Topic);
        await ExchangeDemo.DeclareAsync(broker, "edi.orders", ExchangeType.Fanout);
        await ExchangeDemo.DeclareAsync(broker, "edi.shipping", ExchangeType.Direct);
        foreach (var queue in new[] { "edi-audit", "order-entry", "credit-check", "asn-partner-a", "asn-partner-b" })
            await ExchangeDemo.QueueAsync(broker, queue);
        await ExchangeDemo.BindAsync(broker, "edi", "edi-audit", new BindingRule.RoutingKey("#"));
        await ExchangeDemo.BindAsync(broker, "edi", "order-entry", new BindingRule.RoutingKey("850.partner-a"));
        await ExchangeDemo.BindExchangeAsync(broker, "edi", "edi.orders", new BindingRule.RoutingKey("850.*"));
        await ExchangeDemo.BindExchangeAsync(broker, "edi", "edi.shipping", new BindingRule.RoutingKey("856.*"));
        await ExchangeDemo.BindAsync(broker, "edi.orders", "order-entry", new BindingRule.Fanout());
        await ExchangeDemo.BindAsync(broker, "edi.orders", "credit-check", new BindingRule.Fanout());
        await ExchangeDemo.BindAsync(broker, "edi.shipping", "asn-partner-a", new BindingRule.RoutingKey("856.partner-a"));
        await ExchangeDemo.BindAsync(broker, "edi.shipping", "asn-partner-b", new BindingRule.RoutingKey("856.partner-b"));
        narrator.Data("exchange edi (topic)");
        narrator.Data($"|-- #             -> queue {narrator.Green("edi-audit")}");
        narrator.Data($"|-- 850.partner-a -> queue {narrator.Green("order-entry")}  (a second path to the same queue)");
        narrator.Data($"|-- 850.*         -> exchange {narrator.Cyan("edi.orders")} (fanout)");
        narrator.Data($"|                    |-- queue {narrator.Green("order-entry")}");
        narrator.Data($"|                    `-- queue {narrator.Green("credit-check")}");
        narrator.Data($"`-- 856.*         -> exchange {narrator.Cyan("edi.shipping")} (direct)");
        narrator.Data($"                     |-- 856.partner-a -> queue {narrator.Green("asn-partner-a")}");
        narrator.Data($"                     `-- 856.partner-b -> queue {narrator.Green("asn-partner-b")}");
        narrator.Pause(1500);

        narrator.Step("Publish to the root exchange; each message flows down the tree.");
        var cases = new (string Key, string Expected)[]
        {
            ("850.partner-a", "credit-check, edi-audit, order-entry"),
            ("856.partner-b", "asn-partner-b, edi-audit"),
            ("810.partner-a", "edi-audit"),
        };
        var mismatches = 0;
        foreach (var (key, expected) in cases)
        {
            var routed = await ExchangeDemo.PublishAsync(broker, "edi", key, "doc " + key);
            var reached = routed.IsSuccess ? ExchangeDemo.Queues(routed.Value) : routed.Error.Code.ToString();
            if (reached != expected)
                mismatches++;
            narrator.Data($"\"{key}\" -> {narrator.Green(reached)}{(reached == expected ? "" : narrator.Red("  expected " + expected))}");
            narrator.Pause(300);
        }

        var orderEntry = await ExchangeDemo.ReadAsync(broker, "order-entry");
        var copies = orderEntry.Count(m => ExchangeDemo.Text(m.Message.Value) == "doc 850.partner-a");
        narrator.Say($"order-entry is reached by two paths and holds the 850 message {copies} time{(copies == 1 ? "" : "s")}.");

        narrator.Step("Try to bind edi.orders back to edi. That would make a cycle.");
        var cycle = await broker.ExchangeAsync(c => c.HandleAsync(new Bind("edi.orders", new BindingDestination.ToExchange("edi"), new BindingRule.Fanout())));
        var cycleRefused = cycle.IsFailure && cycle.Error.Code == ExchangeErrorCode.Cycle;
        narrator.Data($"bind exchange edi.orders -> exchange edi: {narrator.Red(cycle.IsFailure ? cycle.Error.Code.ToString() : "bound")}");
        if (cycle.IsFailure)
            narrator.Data(narrator.Dim(cycle.Error.Message));

        ExchangeDemo.Report(narrator, mismatches == 0 && cycleRefused && copies == 1,
            "the tree routes every message, each queue gets it once, and the cycle is refused at bind time");
        return new ExchangeTreeOutcome(mismatches, cycleRefused, cycle.IsFailure ? cycle.Error.Message : "", copies);
    }
}
