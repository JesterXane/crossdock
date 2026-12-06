using Crossdock.Messaging.Broker;
using Crossdock.Messaging.Storage;
using Crossdock.Messaging.Topics;
using Microsoft.EntityFrameworkCore;
using Microsoft.Extensions.DependencyInjection;
using Microsoft.Extensions.Hosting;
using Microsoft.Extensions.Time.Testing;
using static Crossdock.Messaging.Tests.TopicTestKit;

namespace Crossdock.Messaging.Tests;

/// <summary>The log cleaner as a hosted service: it cleans every open partition and retires drained sealed partitions.</summary>
public sealed class HostedCleanerTests : IAsyncLifetime
{
    private readonly FakeTimeProvider _time = new(new DateTimeOffset(2026, 12, 6, 0, 0, 0, TimeSpan.Zero));
    private MessagingTestHost _host = null!;

    public async Task InitializeAsync() => _host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { Time = _time });

    public async Task DisposeAsync() => await _host.DisposeAsync();

    [Fact]
    public void The_cleaner_and_the_auto_scaler_run_as_hosted_services()
    {
        var hosted = _host.Services.GetServices<IHostedService>().Select(s => s.GetType()).ToList();
        Assert.Contains(typeof(LogCleanerService), hosted);
        Assert.Contains(typeof(Autoscaling.AutoscalerService), hosted);
        Assert.Equal(TimeSpan.FromMinutes(5), LogCleanerService.Interval);
    }

    [Fact]
    public async Task Every_five_minutes_retention_runs_on_every_partition_and_a_drained_sealed_partition_is_retired()
    {
        await _host.CreateTopicAsync("cleaned", 1, LogConfig.Default with { SegmentBytes = 4096, RetentionMs = 60_000 });
        var broker = _host.Get<MessageBroker>();
        for (var round = 0; round < 10; round++)
            Assert.True((await broker.PublishAsync("cleaned", [.. Enumerable.Range(0, 20).Select(k => Message(k, round))])).IsSuccess);
        var topic = await _host.TopicAsync("cleaned");
        var parent = topic.Layout.Active.Single();
        var parentDirectory = topic.Handle(parent.Id)!.Directory;
        var split = await _host.SplitAsync("cleaned", parent.Id);
        Assert.True(split.IsSuccess);
        var child = split.Value.Created[0];
        var childLog = topic.Handle(child.Id)!.Log!;
        for (var round = 10; round < 40; round++)
            Assert.True((await broker.PublishAsync("cleaned", [.. Enumerable.Range(0, 20).Select(k => Message(k, round))])).IsSuccess);
        var childSegments = childLog.Segments.Count;
        Assert.True(childSegments > 1);

        // Nothing happens before the interval: the sealed parent is still readable.
        _time.Advance(TimeSpan.FromMinutes(4));
        await Task.Delay(100);
        Assert.NotNull(topic.Handle(parent.Id)!.Log);

        // At 5 minutes the cleaner runs: every record is older than retention.ms (60 s).
        _time.Advance(TimeSpan.FromMinutes(1));
        await WaitForAsync(() => topic.Handle(parent.Id)!.Log is null && childLog.Segments.Count == 1);
        Assert.True(childLog.LogStartOffset > 0); // the child's closed segments went too; its active segment stays

        Assert.False(Directory.Exists(parentDirectory));
        Assert.True(Directory.Exists(topic.Handle(child.Id)!.Directory));

        // The metadata stays: the parent is sealed, its lineage is recorded, and a reader treats it as read.
        await using var scope = _host.Scope();
        Assert.True(await scope.Db().PartitionSeals.AnyAsync(s => s.PartitionId == parent.Id));
        Assert.Equal(2, await scope.Db().PartitionLineage.CountAsync(l => l.ParentId == parent.Id));
        var reader = new TopicReader(topic, HashRange.Full);
        var left = reader.Poll(100_000);
        Assert.Contains(parent.Id, reader.Finished);
        Assert.Equal(
            split.Value.Created.Sum(c => topic.Handle(c.Id)!.Log!.LogEndOffset - topic.Handle(c.Id)!.Log!.LogStartOffset),
            left.Count);

        Assert.True((await broker.PublishAsync("cleaned", [Message(1, 40)])).IsSuccess);
        Assert.Single(reader.Poll());
    }

    [Fact]
    public async Task A_retired_partition_stays_retired_after_a_restart()
    {
        var host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { BackgroundServices = false, Time = _time });
        try
        {
            await host.CreateTopicAsync("retired", 1, LogConfig.Default with { SegmentBytes = 4096, RetentionMs = 1_000 });
            Assert.True((await host.Get<MessageBroker>().PublishAsync("retired", [Message(1, 0)])).IsSuccess);
            var topic = await host.TopicAsync("retired");
            var parent = topic.Layout.Active.Single();
            Assert.True((await host.SplitAsync("retired", parent.Id)).IsSuccess);
            _time.Advance(TimeSpan.FromSeconds(5));
            host.Get<LogCleanerService>().RunOnce();
            Assert.Null(topic.Handle(parent.Id)!.Log);
            await host.StopAsync();

            await using var restarted = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { BackgroundServices = false, Time = _time, Reuse = host });
            var reopened = await restarted.TopicAsync("retired");
            Assert.Null(reopened.Handle(parent.Id)!.Log);
            Assert.False(Directory.Exists(reopened.Handle(parent.Id)!.Directory));
            Assert.Equal(2, reopened.Layout.Active.Count);
        }
        finally
        {
            await host.DisposeAsync();
        }
    }

    private static async Task WaitForAsync(Func<bool> condition)
    {
        var deadline = DateTime.UtcNow + TimeSpan.FromSeconds(20);
        while (!condition())
        {
            Assert.True(DateTime.UtcNow < deadline, "Timed out waiting for the cleaner.");
            await Task.Delay(10);
        }
    }
}
