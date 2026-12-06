using Crossdock.Messaging.Broker;
using Crossdock.Messaging.Exchanges.StoreOnce;

namespace Crossdock.Messaging.Exchanges;

/// <summary>
/// Reads a queue: its topic's records, read like any topic (per-key order across splits and merges, from the first retained
/// offset), with every pointer resolved to the message it points at in the exchange log. A reader sees real messages and
/// never a pointer. Replaying a queue is reading it with a new reader. Not thread-safe: one reader serves one consumer.
/// </summary>
internal sealed class QueueReader(ExchangeBroker broker, TopicReader reader)
{
    /// <summary>The underlying topic reader (positions are offsets of the queue's partitions).</summary>
    public TopicReader Topic => reader;

    /// <summary>Reads up to about <paramref name="maxRecords"/> messages; an empty list when nothing new is available.</summary>
    public IReadOnlyList<QueueMessage> Poll(int maxRecords = 10_000)
    {
        var records = reader.Poll(maxRecords);
        var messages = new List<QueueMessage>(records.Count);
        foreach (var record in records)
        {
            if (record.Record.IsPointer && record.Record.Value is { } value)
            {
                var position = PointerRecord.Decode(value);
                var (message, routingKey) = broker.Resolve(position);
                messages.Add(new QueueMessage(record.PartitionId, record.Record.Offset, routingKey, position, message));
            }
            else
            {
                // A record written straight to the queue's topic (not through an exchange): returned as it is.
                messages.Add(new QueueMessage(record.PartitionId, record.Record.Offset, "", null, record.Record));
            }
        }

        return messages;
    }
}
