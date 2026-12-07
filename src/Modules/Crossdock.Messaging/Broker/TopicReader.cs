using Crossdock.Messaging.Storage;
using Crossdock.Messaging.Topics;

namespace Crossdock.Messaging.Broker;

/// <summary>A record read from a topic, and the partition it came from (offsets are per partition).</summary>
internal sealed record TopicRecord(Guid PartitionId, LogRecord Record);

/// <summary>
/// Reads the records of one hash range of a topic, following lineage: a partition is read only after every parent that
/// overlaps the range has been read up to its seal's end offset. A key's records before a split or merge are therefore
/// always read before its records after it, so per-key order holds across splits and merges.
/// </summary>
/// <remarks>
/// <para>
/// Every partition (sealed or active) whose range overlaps the reader's range is read, from its first retained offset. When
/// a partition's range lies only partly inside the reader's range, a keyed record is returned when its key hash is in the
/// range, and a keyless record when the partition's range starts in it, so readers whose ranges tile the hash space see
/// every record exactly once.
/// </para>
/// <para>
/// Offsets stay per partition (<see cref="Positions"/>). The reader stores nothing; consumer groups (<see cref="Groups.GroupRuntime"/>)
/// store their acks in __consumer_offsets. Not thread-safe: one reader serves one consumer.
/// </para>
/// </remarks>
internal sealed class TopicReader(TopicLog topic, HashRange range)
{
    private readonly Dictionary<Guid, long> _positions = [];
    private readonly HashSet<Guid> _finished = [];

    public HashRange Range => range;

    public TopicLog Topic => topic;

    /// <summary>The next offset to read, per partition read so far.</summary>
    public IReadOnlyDictionary<Guid, long> Positions => _positions;

    /// <summary>The sealed partitions read to their end.</summary>
    public IReadOnlySet<Guid> Finished => _finished;

    /// <summary>
    /// Sets the next offset to read in a partition, for a reader that stored where it got to (a reply inbox's read position,
    /// MSG 8). Records below it are not returned; an offset below the partition's first retained one reads from that one.
    /// </summary>
    public void Seek(Guid partitionId, long offset)
    {
        ArgumentOutOfRangeException.ThrowIfNegative(offset);
        _positions[partitionId] = offset;
    }

    /// <summary>
    /// Reads up to about <paramref name="maxRecords"/> records (whole batches, so a little more is possible). Returns an
    /// empty list when nothing new is available.
    /// </summary>
    public IReadOnlyList<TopicRecord> Poll(int maxRecords = 10_000, int maxBytesPerRead = 1024 * 1024)
    {
        ArgumentOutOfRangeException.ThrowIfNegativeOrZero(maxRecords);
        var output = new List<TopicRecord>();
        var progress = true;
        while (progress && output.Count < maxRecords && !topic.IsClosed)
        {
            progress = false;
            var layout = topic.Layout;
            foreach (var partition in layout.Partitions)
            {
                if (output.Count >= maxRecords)
                    break;
                if (!partition.Range.Overlaps(range) || _finished.Contains(partition.Id) || !ParentsFinished(layout, partition))
                    continue;
                progress |= ReadPartition(partition, output, maxRecords, maxBytesPerRead);
            }
        }

        return output;
    }

    /// <summary>True when every parent of the partition that overlaps the range has been read to its end.</summary>
    private bool ParentsFinished(TopicLayout layout, PartitionInfo partition) =>
        partition.Parents.All(id => layout.Find(id) is not { } parent || !parent.Range.Overlaps(range) || _finished.Contains(id));

    private bool ReadPartition(PartitionInfo partition, List<TopicRecord> output, int maxRecords, int maxBytes)
    {
        var handle = topic.Handle(partition.Id);
        var log = handle?.Log;
        var seal = partition.Seal;
        if (log is null)
        {
            // Retired: retention deleted all of a sealed partition's data, so there is nothing left to read.
            return seal is not null && _finished.Add(partition.Id);
        }

        var whole = range.Contains(partition.Range);
        var ownsKeyless = range.Contains(partition.Range.Start);
        var progress = false;
        try
        {
            var position = _positions.TryGetValue(partition.Id, out var p) ? p : log.LogStartOffset;
            var from = position;
            var end = seal?.EndOffset ?? log.LogEndOffset;
            while (position < end && output.Count < maxRecords)
            {
                var read = log.Read(position, maxBytes);
                if (read.IsFailure)
                {
                    if (read.Error.LogStartOffset > position)
                    {
                        position = read.Error.LogStartOffset; // retention deleted the records we had not read: go on from the oldest left
                        progress = true;
                        continue;
                    }

                    break;
                }

                foreach (var record in read.Value.Records)
                {
                    if (record.Offset >= end)
                        break;
                    if (record.Offset < from || record.IsReserved)
                        continue; // a store-once manifest or routing key in an exchange log: not a message
                    if (whole || (record.Key is { } key ? range.Contains(KeyHash.Of(key)) : ownsKeyless))
                        output.Add(new TopicRecord(partition.Id, record));
                }

                if (read.Value.NextOffset <= position)
                    break;
                position = Math.Min(read.Value.NextOffset, end);
                progress = true;
            }

            _positions[partition.Id] = position;
            if (seal is not null && position >= seal.EndOffset)
                progress |= _finished.Add(partition.Id);
        }
        catch (ObjectDisposedException)
        {
            // The partition was retired (its data deleted by retention) or the topic closed while we read.
            if (seal is not null && handle!.Log is null)
                progress |= _finished.Add(partition.Id);
        }

        return progress;
    }
}
