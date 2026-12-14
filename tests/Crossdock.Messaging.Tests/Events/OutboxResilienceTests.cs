using Crossdock.Eventing.Outbox;
using Crossdock.Resilience;
using Crossdock.Wire.Events;
using Microsoft.EntityFrameworkCore;
using Microsoft.Extensions.DependencyInjection;
using static Crossdock.Messaging.Tests.Events.EventsHost;

namespace Crossdock.Messaging.Tests.Events;

/// <summary>
/// ARCH 13: the outbox's publish runs through the broker's resilience pipeline (dependency <c>messaging</c>, policy
/// <c>outbox-publish</c>). Only outages count against the breaker (decision 33), and a rejected publish leaves its event in
/// the outbox, held like an unavailable broker.
/// </summary>
public sealed class OutboxResilienceTests
{
    [Fact]
    public async Task Every_outbox_of_a_process_shares_one_pipeline_for_the_broker_on_the_outbox_publish_policy()
    {
        await using var host = await EventsHost.StartAsync();
        var pipeline = Pipeline(host);
        Assert.Equal("messaging", pipeline.Dependency);
        Assert.Same(Policies.OutboxPublish, pipeline.Policy);
        Assert.Null(pipeline.Policy.Retry);
        Assert.Null(pipeline.Policy.Budget);
    }

    [Fact]
    public async Task Unavailable_publishes_open_the_breaker_and_then_events_stay_in_the_outbox_without_reaching_the_broker()
    {
        var probe = new RecordingProbe();
        var failing = 1;
        await using var host = await EventsHost.StartAsync(new EventsHostOptions
        {
            Probe = probe,
            WrapPublisher = inner => new FailingPublisher(inner, _ => Volatile.Read(ref failing) == 1
                ? new EventPublishError(EventPublishErrorCode.Unavailable, "the broker is down")
                : null),
        });
        var pipeline = Pipeline(host);

        // The breaker opens once its window holds minimum-calls (100) outcomes, half of them failures.
        var minimum = pipeline.Policy.Breaker!.MinimumCalls;
        for (var i = 0; i < minimum; i++)
            await host.PlaceOrderAsync(Guid.CreateVersion7(), $"DOWN-{i}", 1);
        await EventuallyAsync(() => Task.FromResult(pipeline.BreakerState == BreakerState.Open), "the breaker open");

        Volatile.Write(ref failing, 0);
        var calls = pipeline.Counts.Calls;
        var publishing = probe.Publishing.Count;
        var late = Guid.CreateVersion7();
        await host.PlaceOrderAsync(late, "LATE", 1);
        await EventuallyAsync(() => Task.FromResult(probe.Held.Any(h => h.AggregateId == late)), "the late order held");

        Assert.Contains(probe.Held, h => h.AggregateId == late && h.Code == EventPublishErrorCode.Unavailable);
        Assert.Equal(1, await host.ProducerAsync(db => db.Set<OutboxMessage>().CountAsync(m => m.AggregateId == late)));
        Assert.Contains(late, host.Dispatcher().Held);
        Assert.True(pipeline.Counts.Calls > calls);
        Assert.True(pipeline.Counts.Rejected[(int)RejectReason.BreakerOpen] > 0);
        Assert.True(probe.Publishing.Count > publishing); // the probe runs before the pipeline; the broker is never asked
        Assert.DoesNotContain(probe.Published, e => e.AggregateId == late);
    }

    [Fact]
    public async Task Publishes_the_broker_refuses_or_cannot_route_do_not_open_the_breaker()
    {
        var probe = new RecordingProbe();
        var codes = new[] { EventPublishErrorCode.NoRoute, EventPublishErrorCode.Refused, EventPublishErrorCode.Invalid };
        var next = 0;
        await using var host = await EventsHost.StartAsync(new EventsHostOptions
        {
            Probe = probe,
            WrapPublisher = inner => new FailingPublisher(inner, _ =>
                new EventPublishError(codes[(Interlocked.Increment(ref next) - 1) % codes.Length], "the event is the problem")),
        });
        var pipeline = Pipeline(host);

        var minimum = pipeline.Policy.Breaker!.MinimumCalls;
        for (var i = 0; i < minimum + 10; i++)
            await host.PlaceOrderAsync(Guid.CreateVersion7(), $"BAD-{i}", 1);
        await EventuallyAsync(() => Task.FromResult(pipeline.Counts.Calls >= minimum + 10), "the window filled");

        Assert.Equal(BreakerState.Closed, pipeline.BreakerState);
        Assert.All(pipeline.Counts.Rejected, r => Assert.Equal(0, r));
    }

    [Theory]
    [InlineData(EventPublishErrorCode.Unavailable, GrpcCode.Unavailable, true)]
    [InlineData(EventPublishErrorCode.Invalid, GrpcCode.InvalidArgument, false)]
    [InlineData(EventPublishErrorCode.NoRoute, GrpcCode.FailedPrecondition, false)]
    [InlineData(EventPublishErrorCode.Refused, GrpcCode.FailedPrecondition, false)]
    public void A_publish_error_counts_as_its_decision_33_status(EventPublishErrorCode code, uint status, bool failure)
    {
        var got = OutboxDispatcher<TestProducerDbContext>.StatusOf(new PublishFailedException(new EventPublishError(code, "x")));
        Assert.Equal((status, failure), (got, ResiliencePipeline.IsFailure(got)));
    }

    [Fact]
    public void A_publisher_exception_counts_as_unknown_a_breaker_failure()
    {
        var got = OutboxDispatcher<TestProducerDbContext>.StatusOf(new InvalidOperationException("boom"));
        Assert.Equal((GrpcCode.Unknown, true), (got, ResiliencePipeline.IsFailure(got)));
    }

    private static ResilienceDependency Pipeline(MessagingTestHost host) =>
        host.Services.GetRequiredKeyedService<ResilienceDependency>("messaging");
}
