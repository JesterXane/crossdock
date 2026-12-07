using Crossdock.Messaging.Groups;
using Crossdock.Messaging.Groups.Offsets;
using Crossdock.Messaging.Groups.Replay;
using Microsoft.Extensions.Time.Testing;
using static Crossdock.Messaging.Tests.TopicTestKit;

namespace Crossdock.Messaging.Tests.Groups;

/// <summary>
/// MSG 6 new subscribers: a group added after the messages reads them all (earliest, the default), or starts at the latest
/// offset or at a time (Subscribe's one-time start, written as its first snapshot before it reads, and audited).
/// </summary>
public sealed class StartPositionTests : IAsyncLifetime
{
    private readonly FakeTimeProvider _time = new(GroupTestKit.Start);
    private MessagingTestHost _host = null!;

    public async Task InitializeAsync() =>
        _host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { Time = _time, Jitter = FixedJitter.None, BackgroundServices = false });

    public async Task DisposeAsync() => await _host.DisposeAsync();

    private async Task SubscribeAtAsync(string group, string topic, RewindTo start)
    {
        await _host.CreateGroupAsync(group);
        var subscribed = await _host.GroupAsync(c => c.HandleAsync(new Subscribe(group, new SubscriptionTarget.Topic(topic), start)));
        Assert.True(subscribed.IsSuccess, subscribed.IsFailure ? subscribed.Error.Message : null);
    }

    [Fact]
    public async Task Done_when_a_subscriber_added_after_10_000_messages_reads_all_10_000()
    {
        await _host.CreateTopicAsync("orders", 4);
        await _host.CreateGroupAsync("live", topics: ["orders"]);
        var records = Enumerable.Range(0, 10_000).Select(i => Message(i % 500, i / 500)).ToList();
        for (var i = 0; i < records.Count; i += 1_000)
            await _host.PublishAsync("orders", records.GetRange(i, 1_000));
        await (await _host.JoinAsync("live")).DrainAsync();

        await _host.CreateGroupAsync("late", topics: ["orders"]);
        var read = await (await _host.JoinAsync("late")).DrainAsync();

        Assert.Equal(10_000, read.Count);
        Assert.Equal(10_000, read.Select(d => (d.PartitionId, d.Offset)).Distinct().Count());
        GroupTestKit.AssertPerKeyOrder(read, 20);
    }

    [Fact]
    public async Task A_subscriber_that_starts_at_latest_reads_only_what_comes_after()
    {
        await _host.CreateTopicAsync("latest", 2);
        await _host.PublishAsync("latest", [.. Enumerable.Range(0, 100).Select(k => Message(k, 0))]);

        await SubscribeAtAsync("g", "latest", new RewindTo.Latest());
        var member = await _host.JoinAsync("g");
        Assert.Empty(await member.DrainAsync());
        await _host.PublishAsync("latest", [Message(3, 1), Message(4, 1)]);

        Assert.Equal(["key-0003:1", "key-0004:1"], (await member.DrainAsync()).Select(d => d.Text()).Order());
    }

    [Fact]
    public async Task A_subscriber_that_starts_at_a_time_reads_from_the_first_message_stamped_at_or_after_it()
    {
        await _host.CreateTopicAsync("timed", 1);
        for (var i = 0; i < 20; i++)
        {
            await _host.PublishAsync("timed", [Message(0, i)]);
            _time.Advance(TimeSpan.FromSeconds(1));
        }

        await SubscribeAtAsync("g", "timed", new RewindTo.Time(GroupTestKit.Start.AddSeconds(15)));
        var read = await (await _host.JoinAsync("g")).DrainAsync();

        Assert.Equal([15L, 16, 17, 18, 19], read.Select(d => d.Offset));
    }

    [Fact]
    public async Task A_group_that_reads_a_topic_again_in_the_same_process_keeps_saving_its_acks()
    {
        await _host.CreateTopicAsync("again", 1);
        var group = await _host.CreateGroupAsync("g", topics: ["again"]);
        await _host.PublishAsync("again", [.. Enumerable.Range(0, 10).Select(k => Message(k, 0))]);
        var member = await _host.JoinAsync("g");
        foreach (var delivery in member.PollOk())
            await member.AckOkAsync([delivery]); // ten snapshot versions
        Assert.True((await _host.GroupAsync(c => c.HandleAsync(new Unsubscribe("g", new SubscriptionTarget.Topic("again"))))).IsSuccess);
        Assert.True((await _host.GroupAsync(c => c.HandleAsync(new Subscribe("g", new SubscriptionTarget.Topic("again"))))).IsSuccess);
        await _host.PublishAsync("again", [Message(0, 1)]);

        await member.AckOkAsync(member.PollOk());

        var partition = (await _host.TopicAsync("again")).Layout.Active[0].Id;
        Assert.Equal(11, _host.Get<OffsetsStore>().Get(new OffsetKey(group.Id, partition))!.Committed);
    }
}
