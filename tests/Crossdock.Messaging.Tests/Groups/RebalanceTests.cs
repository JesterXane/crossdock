using Crossdock.Messaging.Groups;
using Microsoft.Extensions.Time.Testing;
using static Crossdock.Messaging.Tests.TopicTestKit;

namespace Crossdock.Messaging.Tests.Groups;

/// <summary>Cooperative sticky assignment, and lineage handoff when partitions split and merge while a group consumes.</summary>
public sealed class RebalanceTests : IAsyncLifetime
{
    private readonly FakeTimeProvider _time = new(GroupTestKit.Start);
    private MessagingTestHost _host = null!;

    public async Task InitializeAsync() =>
        _host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { Time = _time, BackgroundServices = false });

    public async Task DisposeAsync() => await _host.DisposeAsync();

    private GroupRuntime Group => _host.Get<GroupCoordinator>().Running.Single();

    [Fact]
    public async Task Adding_a_member_moves_only_some_partitions_and_the_others_keep_delivering_without_a_pause()
    {
        await _host.CreateTopicAsync("orders", 4);
        await _host.CreateGroupAsync("g", topics: ["orders"]);
        await _host.PublishAsync("orders", [.. Enumerable.Range(0, 5).SelectMany(seq => Enumerable.Range(0, 400).Select(k => Message(k, seq)))]);
        var first = await _host.JoinAsync("g");
        var leased = first.PollOk(); // leases messages in all four partitions
        Assert.Equal(4, leased.Select(d => d.PartitionId).Distinct().Count());

        var second = await _host.JoinAsync("g");

        var firstAssignment = first.Assignment().Value;
        Assert.Equal(2, firstAssignment.Owned.Count);
        Assert.Equal(2, firstAssignment.Revoking.Count);
        Assert.Equal(firstAssignment.Revoking, second.Assignment().Value.Incoming);
        Assert.Empty(second.PollOk()); // the moved partitions pause until their leased messages are done

        // The partitions that stay keep delivering: ack their messages and the first member gets more of them at once.
        var kept = leased.Where(d => firstAssignment.Owned.Contains(d.PartitionId)).ToList();
        await first.AckOkAsync(kept);
        var more = first.PollOk();
        Assert.NotEmpty(more);
        Assert.All(more, d => Assert.Contains(d.PartitionId, firstAssignment.Owned));

        // Two seconds later the first member finishes the moved partitions' messages: they move, and only they.
        _time.Advance(TimeSpan.FromSeconds(2));
        first.Heartbeat();
        second.Heartbeat();
        await first.AckOkAsync([.. leased.Where(d => firstAssignment.Revoking.Contains(d.PartitionId))]);
        Assert.Equal(firstAssignment.Revoking, second.Assignment().Value.Owned);
        Assert.Equal(firstAssignment.Owned, first.Assignment().Value.Owned);
        var moved = Group.Handoffs.Where(h => h.From == first.Id).ToList();
        Assert.Equal(2, moved.Count);
        Assert.All(moved, h => Assert.Equal(2_000, h.PauseMs));
        var arrived = second.PollOk();
        Assert.NotEmpty(arrived);
        Assert.All(arrived, d => Assert.Contains(d.PartitionId, firstAssignment.Revoking));
    }

    [Fact]
    public async Task A_split_while_consuming_hands_the_children_to_the_parent_s_owner_once_it_is_drained_and_keeps_per_key_order()
    {
        await _host.CreateTopicAsync("split", 2);
        await _host.CreateGroupAsync("g", topics: ["split"]);
        await _host.PublishAsync("split", [.. Enumerable.Range(0, 2).SelectMany(seq => Enumerable.Range(0, 200).Select(k => Message(k, seq)))]);
        var a = await _host.JoinAsync("g");
        var b = await _host.JoinAsync("g");
        var parent = Assert.Single(a.Assignment().Value.Owned);
        var bPartition = Assert.Single(b.Assignment().Value.Owned);

        var processed = new List<GroupDelivery>();
        var leased = a.PollOk(); // the parent's first messages are leased when it splits
        Assert.NotEmpty(leased);
        var split = await _host.SplitAsync("split", parent);
        Assert.True(split.IsSuccess);
        var children = split.Value.Created.Select(c => c.Id).Order().ToList();
        await _host.PublishAsync("split", [.. Enumerable.Range(2, 2).SelectMany(seq => Enumerable.Range(0, 200).Select(k => Message(k, seq)))]);

        // Until the parent is fully acked, no member gets a child (and the parent's keys are all leased, so nothing comes).
        Assert.Empty(a.PollOk());
        Assert.DoesNotContain(Group.Owners.Keys, children.Contains);
        await a.AckOkAsync(leased);
        processed.AddRange(leased);

        processed.AddRange(await a.DrainAsync());
        var bProcessed = await b.DrainAsync();

        Assert.Equal(children, a.Assignment().Value.Owned);
        Assert.Equal([bPartition], b.Assignment().Value.Owned);
        Assert.All(bProcessed, d => Assert.Equal(bPartition, d.PartitionId));
        var aKeys = processed.Select(d => d.KeyText()).ToHashSet();
        Assert.Empty(aKeys.Intersect(bProcessed.Select(d => d.KeyText())));
        GroupTestKit.AssertPerKeyOrder(processed, 4);
        GroupTestKit.AssertPerKeyOrder(bProcessed, 4);
        Assert.Equal(800, processed.Count + bProcessed.Count);
        var childStart = processed.FindIndex(d => children.Contains(d.PartitionId));
        Assert.True(processed.Take(childStart).All(d => d.PartitionId == parent), "a child message came before the parent was drained");
    }

    [Fact]
    public async Task A_merge_while_consuming_waits_for_both_parents_and_goes_to_the_holder_of_the_left_parent()
    {
        await _host.CreateTopicAsync("merge", 2);
        await _host.CreateGroupAsync("g", topics: ["merge"]);
        await _host.PublishAsync("merge", [.. Enumerable.Range(0, 2).SelectMany(seq => Enumerable.Range(0, 200).Select(k => Message(k, seq)))]);
        var a = await _host.JoinAsync("g");
        var b = await _host.JoinAsync("g");
        var topic = await _host.TopicAsync("merge");
        var (left, right) = (topic.Layout.Active[0].Id, topic.Layout.Active[1].Id);
        var leftOwner = Group.Owners[left] == a.Id ? a : b;
        var rightOwner = leftOwner == a ? b : a;

        var held = rightOwner.PollOk(); // the right parent has leased messages when the partitions merge
        var merged = await _host.MergeAsync("merge", left, right);
        Assert.True(merged.IsSuccess);
        var child = merged.Value.Created.Single().Id;
        await _host.PublishAsync("merge", [.. Enumerable.Range(2, 2).SelectMany(seq => Enumerable.Range(0, 200).Select(k => Message(k, seq)))]);

        var processed = new List<GroupDelivery>();
        processed.AddRange(await leftOwner.DrainAsync()); // drains the left parent; the child waits for the right one
        Assert.DoesNotContain(child, Group.Owners.Keys);
        Assert.DoesNotContain(processed, d => d.PartitionId == child);

        await rightOwner.AckOkAsync(held);
        processed.AddRange(held);
        processed.AddRange(await rightOwner.DrainAsync());
        processed.AddRange(await leftOwner.DrainAsync());

        Assert.Equal(leftOwner.Id, Group.Owners[child]);
        Assert.Equal(800, processed.Count);
        GroupTestKit.AssertPerKeyOrder(processed.OrderBy(d => d.PartitionId == child ? 1 : 0), 4);
        Assert.All(processed.Where(d => d.PartitionId == child), d => Assert.Equal(2, Parse(d.Message).Sequence / 2 * 2));
    }
}
