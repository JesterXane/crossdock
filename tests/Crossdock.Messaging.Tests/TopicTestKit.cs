using System.Globalization;
using System.Text;
using Crossdock.Messaging.Broker;
using Crossdock.Messaging.Storage;
using Crossdock.Messaging.Topics;

namespace Crossdock.Messaging.Tests;

/// <summary>Shared helpers for topic, partition and reader tests.</summary>
internal static class TopicTestKit
{
    public const string Actor = "test:user";

    /// <summary>Small segments, so tests roll often and stay fast.</summary>
    public static LogConfig SmallSegments(int segmentBytes = 64 * 1024) => new() { SegmentBytes = segmentBytes, IndexIntervalBytes = 1024 };

    public static async Task<TopicDefinition> CreateTopicAsync(
        this MessagingTestHost host, string name, int partitions, LogConfig? config = null, PartitionBounds? bounds = null, AutoscaleSettings? autoscale = null)
    {
        await using var scope = host.Scope(Actor);
        var result = await scope.Get<TopicCommands>().HandleAsync(new CreateTopic(name, config ?? SmallSegments(), partitions, bounds, autoscale));
        Assert.True(result.IsSuccess, result.IsFailure ? result.Error.Message : null);
        return result.Value;
    }

    public static async Task<Crossdock.Contracts.Result<Repartitioned, TopicError>> SplitAsync(
        this MessagingTestHost host, string topic, Guid partitionId, params ulong[] points)
    {
        await using var scope = host.Scope(Actor);
        return await scope.Get<TopicCommands>().HandleAsync(new SplitPartition(topic, partitionId, points.Length == 0 ? null : points));
    }

    public static async Task<Crossdock.Contracts.Result<Repartitioned, TopicError>> MergeAsync(this MessagingTestHost host, string topic, Guid first, Guid second)
    {
        await using var scope = host.Scope(Actor);
        return await scope.Get<TopicCommands>().HandleAsync(new MergePartitions(topic, first, second));
    }

    public static async Task<TopicLog> TopicAsync(this MessagingTestHost host, string name) =>
        await host.Get<MessageBroker>().GetTopicAsync(name) ?? throw new InvalidOperationException($"No topic {name}.");

    public static string Key(int key) => "key-" + key.ToString("D4", CultureInfo.InvariantCulture);

    /// <summary>A record whose value names its key and its sequence number within that key.</summary>
    public static AppendRecord Message(int key, int sequence, int padding = 0) =>
        new(Encoding.UTF8.GetBytes(Key(key)), Encoding.UTF8.GetBytes($"{Key(key)}:{sequence.ToString(CultureInfo.InvariantCulture)}{new string('.', padding)}"));

    /// <summary>The key and sequence number of a <see cref="Message"/>.</summary>
    public static (string Key, int Sequence) Parse(LogRecord record)
    {
        var text = Encoding.UTF8.GetString(record.Value!).TrimEnd('.');
        var colon = text.LastIndexOf(':');
        return (text[..colon], int.Parse(text.AsSpan(colon + 1), CultureInfo.InvariantCulture));
    }

    /// <summary>Polls the reader until it has returned <paramref name="expected"/> records (or fails after a timeout).</summary>
    public static List<TopicRecord> ReadAtLeast(TopicReader reader, int expected, TimeSpan? timeout = null)
    {
        var records = new List<TopicRecord>();
        var deadline = DateTime.UtcNow + (timeout ?? TimeSpan.FromSeconds(30));
        while (records.Count < expected)
        {
            var batch = reader.Poll(5_000);
            records.AddRange(batch);
            if (batch.Count == 0)
            {
                Assert.True(DateTime.UtcNow < deadline, $"Read {records.Count} of {expected} records before the timeout.");
                Thread.Sleep(5);
            }
        }

        return records;
    }

    /// <summary>Every record stored in every partition log of the topic (sealed partitions included), read straight from the logs.</summary>
    public static List<TopicRecord> ReadEveryLog(TopicLog topic)
    {
        var records = new List<TopicRecord>();
        foreach (var handle in topic.Handles)
        {
            var log = handle.Log;
            if (log is null)
                continue;
            var offset = log.LogStartOffset;
            while (offset < log.LogEndOffset)
            {
                var read = log.Read(offset);
                Assert.True(read.IsSuccess);
                records.AddRange(read.Value.Records.Select(r => new TopicRecord(handle.Id, r)));
                offset = read.Value.NextOffset;
            }
        }

        return records;
    }

    /// <summary>Asserts each key's sequence numbers come in order 0, 1, 2, ... with none missing or repeated.</summary>
    public static void AssertPerKeyOrder(IEnumerable<TopicRecord> records, int? expectedPerKey = null)
    {
        var next = new Dictionary<string, int>();
        foreach (var record in records)
        {
            var (key, sequence) = Parse(record.Record);
            var expected = next.GetValueOrDefault(key);
            if (sequence != expected)
                Assert.Fail($"Key {key}: read sequence {sequence} where {expected} was next (partition {record.PartitionId}, offset {record.Record.Offset}).");
            next[key] = expected + 1;
        }

        if (expectedPerKey is { } count)
            Assert.All(next.Values, n => Assert.Equal(count, n));
    }
}
