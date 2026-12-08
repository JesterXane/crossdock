using Crossdock.Contracts.Messaging;
using Crossdock.Eventing.Inbox;
using Microsoft.EntityFrameworkCore;
using static Crossdock.Messaging.Tests.Events.EventsHost;

namespace Crossdock.Messaging.Tests.Events;

/// <summary>
/// MSG 9 review: the inbox forgets a message only when no position of it remains and it was handled longer ago than the
/// prune grace (by default the handler queue's retention), so a copy appended but not yet delivered when retention takes
/// the first copy still finds the message.
/// </summary>
public sealed class InboxPruneGraceTests
{
    [Fact]
    public async Task A_copy_appended_but_not_yet_delivered_when_retention_takes_the_first_copy_is_skipped_as_a_duplicate()
    {
        var probe = new RecordingProbe();
        PausingSubscriber? subscriber = null;
        await using var host = await EventsHost.StartAsync(new EventsHostOptions
        {
            Probe = probe,
            WrapSubscriber = inner => subscriber = new PausingSubscriber(inner),
        });
        await host.PlaceOrderAsync(Guid.CreateVersion7(), "SKU-1", 4);
        await EventuallyAsync(() => probe.Handled.Count == 1, "the first copy handled at offset 0");

        // The consumer lags: it polls nothing while a second copy (an outbox republish) is appended in a new segment.
        subscriber!.Pause();
        await EventuallyAsync(() => subscriber.PausedPolls > 0, "a poll withheld");
        var log = OutboxBehaviourTests.QueueLog(host);
        Assert.True(log.Roll());
        Assert.True((await host.Get<IEventPublisher>().PublishAsync(probe.Published.Single())).IsSuccess);
        Assert.Equal(2, log.LogEndOffset);

        // Retention takes the first copy's segment; the second copy is retained but has no inbox position yet.
        await OutboxReviewFixTests.ExpireClosedSegmentsAsync(log);
        Assert.Equal(1, log.LogStartOffset);
        Assert.Equal(0, await host.ReserveRunner().PruneAsync());
        Assert.Equal(1, await host.InboxCountAsync()); // handled within the grace (the queue's 7-day retention): kept
        Assert.Equal(0, await host.ConsumerAsync(db => db.Set<InboxMessagePosition>().CountAsync())); // the stale position went

        // The consumer catches up: the second copy is a duplicate, and the effect ran once.
        subscriber.Resume();
        await EventuallyAsync(() => probe.Duplicates.Count == 1, "the second copy skipped by the inbox");
        Assert.Single(probe.Handled);
        Assert.Single(await host.ReceiptsAsync());
        Assert.Equal(4, (await host.ConsumerAsync(db => db.Stock.SingleAsync())).Reserved);
        Assert.Equal([1L], (await host.ConsumerAsync(db => db.Set<InboxMessagePosition>().ToListAsync())).Select(p => p.QueueOffset));
    }

    [Fact]
    public async Task A_queue_that_deletes_nothing_by_age_keeps_a_handled_message_with_no_position_left()
    {
        var probe = new RecordingProbe();
        await using var host = await EventsHost.StartAsync(new EventsHostOptions { Probe = probe });
        await host.PlaceOrderAsync(Guid.CreateVersion7(), "SKU-1", 1);
        await EventuallyAsync(() => probe.Handled.Count == 1, "the event handled at offset 0");

        // The queue topic is configured to compact only: the broker deletes nothing by age, so a copy may wait for ever.
        var topic = host.Get<Crossdock.Messaging.Exchanges.ExchangeBroker>().FindQueue(ReserveQueue)!.Topic;
        topic.Apply(topic.Definition with { Config = topic.Definition.Config with { CleanupPolicy = Crossdock.Messaging.Storage.CleanupPolicy.Compact } });
        Assert.Equal(TimeSpan.MaxValue, Crossdock.Messaging.Events.EventBusSubscription.RetentionOf(topic.Definition.Config));
        Assert.Equal(TimeSpan.FromDays(7), Crossdock.Messaging.Events.EventBusSubscription.RetentionOf(Crossdock.Messaging.Storage.LogConfig.Default));

        // The first copy's segment goes anyway (the log alone, as a size limit would): its position is stale and goes.
        var log = OutboxBehaviourTests.QueueLog(host);
        Assert.True(log.Roll());
        var config = log.Config;
        log.Reconfigure(config with { CleanupPolicy = Crossdock.Messaging.Storage.CleanupPolicy.Delete, RetentionMs = 1 });
        await Task.Delay(20);
        log.ApplyRetention();
        log.Reconfigure(config);
        Assert.Equal(1, log.LogStartOffset);

        Assert.Equal(0, await host.ReserveRunner().PruneAsync());
        Assert.Equal(0, await host.ConsumerAsync(db => db.Set<InboxMessagePosition>().CountAsync()));
        Assert.Equal(1, await host.InboxCountAsync()); // no grace ever expires: the message is kept
    }

    /// <summary>A subscriber whose subscriptions poll nothing while paused, as a lagging consumer would.</summary>
    internal sealed class PausingSubscriber(IEventSubscriber inner) : IEventSubscriber
    {
        private int _paused;
        private int _pausedPolls;

        public int PausedPolls => Volatile.Read(ref _pausedPolls);

        public void Pause()
        {
            Volatile.Write(ref _pausedPolls, 0);
            Volatile.Write(ref _paused, 1);
        }

        public void Resume() => Volatile.Write(ref _paused, 0);

        public async Task<Contracts.Result<IEventSubscription, EventSubscribeError>> SubscribeAsync(EventSubscription subscription, CancellationToken cancellationToken = default)
        {
            var subscribed = await inner.SubscribeAsync(subscription, cancellationToken);
            return subscribed.IsFailure ? subscribed : Contracts.Result<IEventSubscription, EventSubscribeError>.Success(new Pausing(subscribed.Value, this));
        }

        private sealed class Pausing(IEventSubscription inner, PausingSubscriber owner) : IEventSubscription
        {
            public async Task<Contracts.Result<IReadOnlyList<EventDelivery>, EventSubscribeError>> PollAsync(int max, TimeSpan wait, CancellationToken cancellationToken = default)
            {
                if (Volatile.Read(ref owner._paused) == 0)
                    return await inner.PollAsync(max, wait, cancellationToken);
                Interlocked.Increment(ref owner._pausedPolls);
                await Task.Delay(TimeSpan.FromMilliseconds(20), cancellationToken);
                return Contracts.Result<IReadOnlyList<EventDelivery>, EventSubscribeError>.Success([]);
            }

            public Task<Contracts.Result<bool, EventSubscribeError>> AckAsync(EventDelivery delivery, CancellationToken cancellationToken = default) => inner.AckAsync(delivery, cancellationToken);

            public Task<Contracts.Result<bool, EventSubscribeError>> NackAsync(EventDelivery delivery, string reason, bool retryable, CancellationToken cancellationToken = default) =>
                inner.NackAsync(delivery, reason, retryable, cancellationToken);

            public Task<Contracts.Result<IReadOnlyList<RedeliverablePosition>, EventSubscribeError>> RedeliverableFromAsync(CancellationToken cancellationToken = default) =>
                inner.RedeliverableFromAsync(cancellationToken);

            public Task<Contracts.Result<TimeSpan, EventSubscribeError>> QueueRetentionAsync(CancellationToken cancellationToken = default) => inner.QueueRetentionAsync(cancellationToken);

            public ValueTask DisposeAsync() => inner.DisposeAsync();
        }
    }
}
