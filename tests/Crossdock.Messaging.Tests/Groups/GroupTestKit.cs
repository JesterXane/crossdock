using System.Text;
using Crossdock.Messaging.Broker;
using Crossdock.Messaging.Groups;
using Crossdock.Messaging.Storage;

namespace Crossdock.Messaging.Tests.Groups;

/// <summary>Shared helpers for consumer group tests.</summary>
internal static class GroupTestKit
{
    public static readonly DateTimeOffset Start = new(2026, 12, 6, 0, 0, 0, TimeSpan.Zero);

    /// <summary>Runs a group command in its own scope (like one request) with the test actor.</summary>
    public static async Task<T> GroupAsync<T>(this MessagingTestHost host, Func<GroupCommands, Task<T>> action)
    {
        await using var scope = host.Scope(ExchangeTestKit.Actor);
        return await action(scope.Get<GroupCommands>());
    }

    /// <summary>Creates a group that reads <paramref name="topics"/> (and <paramref name="queues"/>).</summary>
    public static async Task<GroupDefinition> CreateGroupAsync(
        this MessagingTestHost host, string name, ConsumerGroupSettings? settings = null, string[]? topics = null, string[]? queues = null)
    {
        var created = await host.GroupAsync(c => c.HandleAsync(new CreateGroup(name, settings)));
        Assert.True(created.IsSuccess, created.IsFailure ? created.Error.Message : null);
        foreach (var topic in topics ?? [])
            Assert.True((await host.GroupAsync(c => c.HandleAsync(new Subscribe(name, new SubscriptionTarget.Topic(topic))))).IsSuccess);
        foreach (var queue in queues ?? [])
            Assert.True((await host.GroupAsync(c => c.HandleAsync(new Subscribe(name, new SubscriptionTarget.Queue(queue))))).IsSuccess);
        return created.Value;
    }

    public static async Task<GroupMember> JoinAsync(this MessagingTestHost host, string group, string? instanceId = null)
    {
        var joined = await host.Get<GroupCoordinator>().JoinAsync(group, instanceId);
        Assert.True(joined.IsSuccess, joined.IsFailure ? joined.Error.Message : null);
        return joined.Value;
    }

    public static async Task PublishAsync(this MessagingTestHost host, string topic, IReadOnlyList<AppendRecord> records)
    {
        var result = await host.Get<MessageBroker>().PublishAsync(topic, records);
        Assert.True(result.IsSuccess, result.IsFailure ? result.Error.Message : null);
    }

    public static IReadOnlyList<GroupDelivery> PollOk(this GroupMember member, int max = 10_000)
    {
        var result = member.Poll(max);
        Assert.True(result.IsSuccess, result.IsFailure ? result.Error.Message : null);
        return result.Value;
    }

    public static async Task AckOkAsync(this GroupMember member, IReadOnlyList<GroupDelivery> deliveries)
    {
        if (deliveries.Count == 0)
            return;
        var result = await member.AckAsync(deliveries);
        Assert.True(result.IsSuccess, result.IsFailure ? result.Error.Message : null);
    }

    /// <summary>Polls and acks until nothing is delivered; returns every delivery in the order it was made.</summary>
    public static async Task<List<GroupDelivery>> DrainAsync(this GroupMember member, int rounds = 1_000)
    {
        var all = new List<GroupDelivery>();
        for (var i = 0; i < rounds; i++)
        {
            var batch = member.PollOk();
            if (batch.Count == 0)
                break;
            all.AddRange(batch);
            await member.AckOkAsync(batch);
        }

        return all;
    }

    public static string Text(this GroupDelivery delivery) => Encoding.UTF8.GetString(delivery.Message.Value!);

    public static string KeyText(this GroupDelivery delivery) => delivery.Message.Key is { } key ? Encoding.UTF8.GetString(key) : "";

    /// <summary>Asserts every key's deliveries are in sequence order 0, 1, 2, ... (values made by <see cref="TopicTestKit.Message"/>).</summary>
    public static void AssertPerKeyOrder(IEnumerable<GroupDelivery> processed, int? expectedPerKey = null) =>
        TopicTestKit.AssertPerKeyOrder(processed.Select(d => new TopicRecord(d.PartitionId, d.Message)), expectedPerKey);
}
