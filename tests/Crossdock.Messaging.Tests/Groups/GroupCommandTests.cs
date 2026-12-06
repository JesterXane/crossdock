using Crossdock.Infrastructure.ChangeLog;
using Crossdock.Messaging.Groups;
using Crossdock.Messaging.Topics;
using Microsoft.EntityFrameworkCore;

namespace Crossdock.Messaging.Tests.Groups;

public class GroupCommandTests
{
    [Fact]
    public async Task A_new_group_gets_a_settings_row_with_the_defaults()
    {
        await using var host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { BackgroundServices = false });

        var created = await host.GroupAsync(c => c.HandleAsync(new CreateGroup("billing")));

        Assert.True(created.IsSuccess);
        await using var scope = host.Scope();
        var row = await scope.Db().GroupSettings.SingleAsync(s => s.GroupId == created.Value.Id);
        Assert.Equal((45_000L, 30_000L, 1_000), (row.SessionTimeoutMs, row.VisibilityTimeoutMs, row.MaxKeysInFlight));
        var found = await scope.Get<GroupRegistry>().FindAsync("billing");
        Assert.Equal(ConsumerGroupSettings.Default, found!.Settings);
    }

    [Fact]
    public async Task Duplicate_names_bad_names_and_bad_settings_are_refused()
    {
        await using var host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { BackgroundServices = false });
        await host.GroupAsync(c => c.HandleAsync(new CreateGroup("g")));

        Assert.Equal(GroupErrorCode.GroupExists, (await host.GroupAsync(c => c.HandleAsync(new CreateGroup("g")))).Error.Code);
        Assert.Equal(GroupErrorCode.InvalidName, (await host.GroupAsync(c => c.HandleAsync(new CreateGroup("bad name")))).Error.Code);
        Assert.Equal(GroupErrorCode.InvalidSettings, (await host.GroupAsync(c => c.HandleAsync(
            new CreateGroup("h", new ConsumerGroupSettings { MaxKeysInFlight = 0 })))).Error.Code);
        Assert.Equal(GroupErrorCode.GroupNotFound, (await host.GroupAsync(c => c.HandleAsync(
            new ChangeGroupSettings("missing", ConsumerGroupSettings.Default)))).Error.Code);
    }

    [Fact]
    public async Task Settings_change_in_place()
    {
        await using var host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { BackgroundServices = false });
        await host.GroupAsync(c => c.HandleAsync(new CreateGroup("g")));

        var changed = await host.GroupAsync(c => c.HandleAsync(new ChangeGroupSettings("g", new ConsumerGroupSettings { VisibilityTimeoutMs = 5_000, MaxKeysInFlight = 8 })));

        Assert.Equal(5_000, changed.Value.Settings.VisibilityTimeoutMs);
        Assert.Equal(8, changed.Value.Settings.MaxKeysInFlight);
    }

    [Fact]
    public async Task A_group_subscribes_to_topics_and_to_queues_through_their_topic_but_not_to_internal_topics()
    {
        await using var host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { BackgroundServices = false });
        await host.CreateTopicAsync("orders", 1);
        await host.DeclareQueueAsync("picks");
        await host.GroupAsync(c => c.HandleAsync(new CreateGroup("g")));

        var topic = await host.GroupAsync(c => c.HandleAsync(new Subscribe("g", new SubscriptionTarget.Topic("orders"))));
        var queue = await host.GroupAsync(c => c.HandleAsync(new Subscribe("g", new SubscriptionTarget.Queue("picks"))));

        Assert.True(topic.IsSuccess);
        Assert.Equal(("__queue.picks", "picks"), (queue.Value.TopicName, queue.Value.Queue));
        Assert.Equal(GroupErrorCode.AlreadySubscribed, (await host.GroupAsync(c => c.HandleAsync(new Subscribe("g", new SubscriptionTarget.Topic("orders"))))).Error.Code);
        Assert.Equal(GroupErrorCode.TopicNotFound, (await host.GroupAsync(c => c.HandleAsync(new Subscribe("g", new SubscriptionTarget.Topic("__queue.picks"))))).Error.Code);
        Assert.Equal(GroupErrorCode.QueueNotFound, (await host.GroupAsync(c => c.HandleAsync(new Subscribe("g", new SubscriptionTarget.Queue("nope"))))).Error.Code);

        await using (var scope = host.Scope())
        {
            var group = await scope.Get<GroupRegistry>().FindAsync("g");
            Assert.Equal(["__queue.picks", "orders"], group!.Subscriptions.Select(s => s.TopicName));
            Assert.Equal([group.Id], await scope.Get<GroupRegistry>().GroupsReadingAsync(topic.Value.TopicId));
        }

        Assert.True((await host.GroupAsync(c => c.HandleAsync(new Unsubscribe("g", new SubscriptionTarget.Topic("orders"))))).IsSuccess);
        Assert.Equal(GroupErrorCode.NotSubscribed, (await host.GroupAsync(c => c.HandleAsync(new Unsubscribe("g", new SubscriptionTarget.Topic("orders"))))).Error.Code);
    }

    [Fact]
    public async Task Deleting_a_topic_deletes_its_subscriptions_through_the_change_log()
    {
        await using var host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { BackgroundServices = false });
        await host.CreateTopicAsync("orders", 1);
        var group = (await host.GroupAsync(c => c.HandleAsync(new CreateGroup("g")))).Value;
        await host.GroupAsync(c => c.HandleAsync(new Subscribe("g", new SubscriptionTarget.Topic("orders"))));

        await using (var scope = host.Scope(ExchangeTestKit.Actor))
            Assert.True((await scope.Get<TopicCommands>().HandleAsync(new DeleteTopic("orders"))).IsSuccess);

        await using var check = host.Scope();
        Assert.False(await check.Db().GroupSubscriptions.AnyAsync(s => s.GroupId == group.Id));
        var deleted = await check.Db().Set<Change>().Where(c => c.Operation == ChangeOperations.Delete).Select(c => c.TableName).Distinct().ToListAsync();
        Assert.Contains("messaging_group_subscriptions", deleted);
    }

    [Fact]
    public async Task Static_members_are_registered_once_and_can_be_removed()
    {
        await using var host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { BackgroundServices = false });
        var group = (await host.GroupAsync(c => c.HandleAsync(new CreateGroup("g")))).Value;

        await using (var scope = host.Scope(ExchangeTestKit.Actor))
        {
            await scope.Get<GroupCommands>().RegisterStaticMemberAsync(group.Id, "picker-1");
            await scope.Get<GroupCommands>().RegisterStaticMemberAsync(group.Id, "picker-1");
        }

        await using (var scope = host.Scope())
            Assert.Equal(["picker-1"], (await scope.Get<GroupRegistry>().FindAsync("g"))!.StaticMembers);

        Assert.True((await host.GroupAsync(c => c.HandleAsync(new RemoveStaticMember("g", "picker-1")))).IsSuccess);
        Assert.Equal(GroupErrorCode.StaticMemberNotFound, (await host.GroupAsync(c => c.HandleAsync(new RemoveStaticMember("g", "picker-1")))).Error.Code);
    }
}
