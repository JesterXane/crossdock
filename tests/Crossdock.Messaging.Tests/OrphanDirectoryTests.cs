using System.Collections.Concurrent;
using Crossdock.Messaging.Broker;
using Crossdock.Messaging.Storage;
using Crossdock.Messaging.Topics;
using Microsoft.Extensions.Logging;
using static Crossdock.Messaging.Tests.TopicTestKit;

namespace Crossdock.Messaging.Tests;

/// <summary>
/// A crash between opening a split's child logs and committing their rows leaves partition directories no row points to.
/// The broker deletes them when it opens the topic, and logs it.
/// </summary>
public sealed class OrphanDirectoryTests
{
    [Fact]
    public async Task A_child_directory_left_by_a_crash_before_the_commit_is_deleted_and_logged_when_the_topic_opens()
    {
        var host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { BackgroundServices = false });
        try
        {
            await host.CreateTopicAsync("orders", 2);
            var broker = host.Get<MessageBroker>();
            Assert.True((await broker.PublishAsync("orders", [.. Enumerable.Range(0, 100).Select(k => Message(k, 0))])).IsSuccess);
            var topic = await host.TopicAsync("orders");
            var parent = topic.Layout.Active[0];

            // The crash: a split prepared its children (directories and empty logs created) but never committed their rows.
            // The process dies, so its files are closed without a seal, a commit or a clean-up.
            var orphans = parent.Range.Divide(2)
                .Select(range => new PartitionInfo(Guid.CreateVersion7(), range, DateTime.UtcNow, null, [parent.Id]))
                .ToList();
            var prepared = topic.Prepare(orphans);
            foreach (var handle in prepared)
            {
                handle.Log!.Append([Message(1, 1)]); // even a child that took data is an orphan without its row
                handle.Log.Dispose();
            }

            Assert.All(prepared, h => Assert.True(Directory.Exists(h.Directory)));
            var unrelated = Path.Combine(topic.Directory, "not-a-partition");
            Directory.CreateDirectory(unrelated);
            var recorded = topic.Layout.Partitions.Select(p => TopicLog.PartitionDirectory(topic.Directory, p.Id)).ToList();
            await host.StopAsync();

            var log = new CapturingLoggerProvider();
            await using var restarted = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { BackgroundServices = false, Reuse = host, Logger = log });
            var reopened = await restarted.TopicAsync("orders");

            Assert.All(prepared, h => Assert.False(Directory.Exists(h.Directory)));
            Assert.True(Directory.Exists(unrelated)); // not named as a partition id: not the broker's to delete
            Assert.All(recorded, d => Assert.True(Directory.Exists(d)));
            Assert.Equal(2, reopened.Layout.Active.Count);
            Assert.True(HashRange.TileTheSpace(reopened.Layout.Active.Select(p => p.Range)));
            Assert.Equal(100, reopened.Handles.Sum(h => h.Log!.LogEndOffset));

            var warnings = log.Entries.Where(e => e.Level == LogLevel.Warning && e.Message.Contains("orphan partition directory", StringComparison.Ordinal)).ToList();
            Assert.Equal(2, warnings.Count);
            Assert.All(orphans, o => Assert.Contains(warnings, w => w.Message.Contains(o.Id.ToString("D"), StringComparison.Ordinal)));

            // The split the crash interrupted can simply be done again.
            Assert.True((await restarted.SplitAsync("orders", parent.Id)).IsSuccess);
        }
        finally
        {
            await host.DisposeAsync();
        }
    }

    [Fact]
    public async Task Opening_a_topic_with_no_orphans_deletes_nothing_and_logs_nothing()
    {
        var host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { BackgroundServices = false });
        try
        {
            await host.CreateTopicAsync("clean", 1);
            var parent = (await host.TopicAsync("clean")).Layout.Active[0];
            Assert.True((await host.SplitAsync("clean", parent.Id)).IsSuccess);
            await host.StopAsync();

            var log = new CapturingLoggerProvider();
            await using var restarted = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { BackgroundServices = false, Reuse = host, Logger = log });
            var reopened = await restarted.TopicAsync("clean");

            Assert.Equal(3, reopened.Layout.Partitions.Count);
            Assert.All(reopened.Handles, h => Assert.True(Directory.Exists(h.Directory)));
            Assert.DoesNotContain(log.Entries, e => e.Message.Contains("orphan", StringComparison.OrdinalIgnoreCase));
        }
        finally
        {
            await host.DisposeAsync();
        }
    }
}

/// <summary>Keeps every log entry of a host, for tests that check what was logged.</summary>
internal sealed class CapturingLoggerProvider : ILoggerProvider
{
    private readonly ConcurrentQueue<(LogLevel Level, string Category, string Message)> _entries = new();

    public IReadOnlyList<(LogLevel Level, string Category, string Message)> Entries => [.. _entries];

    public ILogger CreateLogger(string categoryName) => new Logger(categoryName, _entries);

    public void Dispose()
    {
    }

    private sealed class Logger(string category, ConcurrentQueue<(LogLevel, string, string)> entries) : ILogger
    {
        public IDisposable? BeginScope<TState>(TState state) where TState : notnull => null;

        public bool IsEnabled(LogLevel logLevel) => true;

        public void Log<TState>(LogLevel logLevel, EventId eventId, TState state, Exception? exception, Func<TState, Exception?, string> formatter) =>
            entries.Enqueue((logLevel, category, formatter(state, exception)));
    }
}
