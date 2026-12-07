using System.Collections.Concurrent;
using Crossdock.Contracts;
using Crossdock.Messaging.Scheduling;
using Crossdock.Messaging.Storage;
using Crossdock.Messaging.Topics;
using Microsoft.Extensions.DependencyInjection;
using Microsoft.Extensions.Logging;

namespace Crossdock.Messaging.Broker;

/// <summary>MSG 7: options of a producer's publish to a topic: the messages' own time to live.</summary>
internal sealed record PublishOptions(TimeSpan? Ttl = null);

/// <summary>
/// The broker: the open topics of this process, keyed by name. A topic is opened from its metadata the first time it is
/// used and stays open until it is deleted or the app stops. Internal to the module; no Contracts type and no HTTP yet.
/// </summary>
internal sealed partial class MessageBroker(
    MessagingStorage storage, IServiceScopeFactory scopes, LogCleaner cleaner, TimeProvider time, ILogger<MessageBroker> logger) : IDisposable
{
    private readonly ConcurrentDictionary<string, TopicLog> _topics = new(StringComparer.Ordinal);
    private readonly SemaphoreSlim _opening = new(1, 1);
    private bool _disposed;

    public string DataDirectory => storage.DataDirectory;

    public TimeProvider Time => time;

    /// <summary>The topics open right now.</summary>
    public IReadOnlyCollection<TopicLog> OpenTopics => (IReadOnlyCollection<TopicLog>)_topics.Values;

    /// <summary>data/messaging/&lt;topic&gt;.</summary>
    public string TopicDirectory(string name) => Path.Combine(storage.DataDirectory, name);

    /// <summary>The open topic named <paramref name="name"/>, opening it from its metadata first if needed; null when there is none.</summary>
    public async Task<TopicLog?> GetTopicAsync(string name, CancellationToken cancellationToken = default)
    {
        if (_topics.TryGetValue(name, out var open))
            return open;

        await _opening.WaitAsync(cancellationToken);
        try
        {
            ObjectDisposedException.ThrowIf(_disposed, this);
            if (_topics.TryGetValue(name, out open))
                return open;

            await using var scope = scopes.CreateAsyncScope();
            var registry = scope.ServiceProvider.GetRequiredService<TopicRegistry>();
            var found = await registry.FindAsync(name, cancellationToken);
            if (found.IsFailure)
                return null;

            var layout = await registry.LoadLayoutAsync(found.Value.Id, cancellationToken);
            await DeleteOrphanPartitionDirectoriesAsync(name, layout, registry, cancellationToken);
            var topic = TopicLog.Open(found.Value, layout, TopicDirectory(name), time, cleaner);
            _topics[name] = topic;
            LogOpened(logger, name, layout.Active.Count, layout.Partitions.Count - layout.Active.Count);
            return topic;
        }
        finally
        {
            _opening.Release();
        }
    }

    /// <summary>
    /// Deletes the partition directories under the topic's directory that no messaging_partitions row points to. A crash
    /// between opening a split's or merge's child logs and committing their rows leaves such a directory; no partition will
    /// ever use it, since ids are never reused. Only directories named as a partition id are considered, and one whose id has
    /// a row in any topic is kept. When another open topic shares the directory (names that differ only in case, on a file
    /// system that ignores case), nothing is deleted: that topic may be preparing a split right now.
    /// </summary>
    private async Task DeleteOrphanPartitionDirectoriesAsync(string name, TopicLayout layout, TopicRegistry registry, CancellationToken cancellationToken)
    {
        var directory = TopicDirectory(name);
        if (!Directory.Exists(directory))
            return;
        if (_topics.Keys.Any(open => string.Equals(open, name, StringComparison.OrdinalIgnoreCase)))
            return;

        var known = layout.Partitions.Select(p => p.Id).ToHashSet();
        foreach (var path in Directory.EnumerateDirectories(directory))
        {
            if (!Guid.TryParseExact(Path.GetFileName(path), "D", out var id) || known.Contains(id)
                || await registry.PartitionExistsAsync(id, cancellationToken))
            {
                continue;
            }

            try
            {
                Directory.Delete(path, recursive: true);
                LogOrphanDeleted(logger, name, id, path);
            }
            catch (Exception e) when (e is IOException or UnauthorizedAccessException)
            {
                LogOrphanNotDeleted(logger, e, name, id, path);
            }
        }
    }

    /// <summary>The topic if it is open; does not open it.</summary>
    public TopicLog? TryGetOpen(string name) => _topics.GetValueOrDefault(name);

    /// <summary>
    /// Publishes a producer's records to a topic (see <see cref="TopicLog.PublishAsync"/>). MSG 7: headers with a prefix
    /// only the broker sets are refused, and <paramref name="options"/> can give the records a time to live (the shorter of
    /// it and the topic's wins, from the broker's append time).
    /// </summary>
    public async ValueTask<Result<PublishResult, PublishError>> PublishAsync(
        string topic, IReadOnlyList<AppendRecord> records, CancellationToken cancellationToken = default, PublishOptions? options = null)
    {
        if (ReservedHeaders.FirstForbidden(records) is { } reserved)
            return Result<PublishResult, PublishError>.Failure(new PublishError(PublishErrorCode.ReservedHeader, ReservedHeaders.ForbiddenMessage(reserved)));
        long? ttlMs = null;
        if (options?.Ttl is { } ttl)
        {
            if (TopicCommands.TtlProblem(ttl) is { } problem)
                return Result<PublishResult, PublishError>.Failure(new PublishError(PublishErrorCode.InvalidTtl, problem));
            ttlMs = TopicCommands.ToMs(ttl);
        }

        var log = await GetTopicAsync(topic, cancellationToken);
        return log is null
            ? Result<PublishResult, PublishError>.Failure(new PublishError(PublishErrorCode.TopicNotFound, $"No topic is named '{topic}'."))
            : await log.PublishAsync(records, cancellationToken, expiry: new ExpiryStamp(ttlMs));
    }

    /// <summary>A reader of the topic's records whose key hashes fall in <paramref name="range"/> (the whole space by default).</summary>
    public async Task<TopicReader?> OpenReaderAsync(string topic, HashRange? range = null, CancellationToken cancellationToken = default)
    {
        var log = await GetTopicAsync(topic, cancellationToken);
        return log is null ? null : new TopicReader(log, range ?? HashRange.Full);
    }

    /// <summary>Closes a deleted topic and removes its files. Called by <see cref="TopicCommands"/> after the rows are gone.</summary>
    public void Remove(TopicLog topic)
    {
        _topics.TryRemove(new KeyValuePair<string, TopicLog>(topic.Name, topic));
        topic.Close(deleteFiles: true);
    }

    /// <summary>After a cleaner pass: retires the sealed partitions whose data retention has deleted.</summary>
    public int RetireDrainedPartitions()
    {
        var retired = 0;
        foreach (var topic in _topics.Values)
        {
            foreach (var id in topic.RetireDrainedPartitions())
            {
                LogRetired(logger, topic.Name, id);
                retired++;
            }
        }

        return retired;
    }

    public void Dispose()
    {
        _opening.Wait();
        try
        {
            _disposed = true;
            foreach (var topic in _topics.Values)
                topic.Close(deleteFiles: false);
            _topics.Clear();
        }
        finally
        {
            _opening.Release();
        }
    }

    [LoggerMessage(Level = LogLevel.Information, Message = "Opened topic {Topic}: {Active} active and {Sealed} sealed partitions.")]
    private static partial void LogOpened(ILogger logger, string topic, int active, int @sealed);

    [LoggerMessage(Level = LogLevel.Warning, Message =
        "Deleted orphan partition directory {Path} of topic {Topic}: no partition {PartitionId} was recorded (a split or merge was interrupted before it was committed).")]
    private static partial void LogOrphanDeleted(ILogger logger, string topic, Guid partitionId, string path);

    [LoggerMessage(Level = LogLevel.Error, Message = "Could not delete orphan partition directory {Path} of topic {Topic} (partition {PartitionId}); the next open tries again.")]
    private static partial void LogOrphanNotDeleted(ILogger logger, Exception exception, string topic, Guid partitionId, string path);

    [LoggerMessage(Level = LogLevel.Information, Message = "Retention deleted all data of sealed partition {PartitionId} of topic {Topic}; its directory was removed.")]
    private static partial void LogRetired(ILogger logger, string topic, Guid partitionId);
}
