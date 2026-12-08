using Crossdock.Messaging.Data.Entities;
using Crossdock.Messaging.Groups;
using Crossdock.Messaging.Groups.DeadLetters;
using Crossdock.Messaging.Storage;
using Microsoft.EntityFrameworkCore;
using Microsoft.EntityFrameworkCore.Diagnostics;
using static Crossdock.Messaging.Tests.Groups.DeadLetterTestKit;
using static Crossdock.Messaging.Tests.TopicTestKit;

namespace Crossdock.Messaging.Tests.Groups;

/// <summary>
/// MSG 5: a dead letter is appended to its dead-letter queue first and audited (its DEAD_LETTERED action) just after; the
/// audit is the commit point. Between the two, the letter is not visible: it is not listed, inspected, redriven or discarded,
/// so no command can meet a letter that has no audit row.
/// </summary>
public sealed class DeadLetterVisibilityTests
{
    [Fact]
    public async Task A_dead_letter_appended_but_not_yet_audited_is_invisible_to_every_command_and_appears_once_its_audit_row_is_written()
    {
        var gate = new DeadLetterAuditGate();
        await using var host = await Step("start", MessagingTestHost.StartAsync(new MessagingTestHostOptions { ExtraInterceptors = [gate] }));
        await Step("topic", host.CreateTopicAsync("orders", 1));
        await Step("group", host.CreateGroupAsync("pickers", topics: ["orders"]));
        await Step("publish", host.PublishAsync("orders", [Message(0, 0)]));
        var member = await Step("join", host.JoinAsync("pickers"));
        var delivery = Assert.Single(await PollUntilAsync(member));
        var nack = member.NackAsync(delivery, TimeSpan.Zero, "cannot be decoded", retryable: false); // dead-letters it: append, then audit

        // The letter is in the dead-letter queue's log; its audit row is held back: the window a crash or a slow database opens.
        // The gate is released whatever happens, or the dead-letter worker would hold the host's shutdown.
        try
        {
            await WindowAsync(host, member, gate);
        }
        finally
        {
            gate.Release();
        }

        Assert.True((await Step("nack", nack)).IsSuccess);

        // Once audited, the letter is listed and can be redriven.
        await EventuallyAsync(async () => (await host.LettersAsync("pickers", "orders")).Count == 1);
        var listed = Assert.Single(await Step("list after", host.LettersAsync("pickers", "orders")));
        Assert.Equal(listed.Id, (await Step("redrive after", host.RedriveAsync("pickers", "orders", DeadLetterFilter.All))).DeadLetterIds.Single());
    }

    private static async Task WindowAsync(MessagingTestHost host, GroupMember member, DeadLetterAuditGate gate)
    {
        await gate.Reached.WaitAsync(TimeSpan.FromSeconds(30));
        var dlq = Assert.Single(await Step("dlqs", host.Get<DeadLetterQueues>().OfGroupAsync(member.GroupId)));
        Assert.Equal(1, dlq.Log.LogEndOffset);
        var letterId = DeadLetterFormat.Decode(DeadLetterQueues.ReadAt(dlq.Log, 0)!).Headers.Id;

        Assert.Empty(await Step("list in window", host.LettersAsync("pickers", "orders")));
        var redrive = await Step("redrive in window", host.DlqAsync(c => c.HandleAsync(new RedriveDeadLetters("pickers", DeadLetterTarget.Topic("orders"), DeadLetterFilter.All))));
        Assert.Equal(DeadLetterErrorCode.NothingToRedrive, redrive.Error.Code);
        var inspect = await Step("inspect in window", host.DlqAsync(c => c.HandleAsync(new InspectDeadLetter("pickers", DeadLetterTarget.Topic("orders"), letterId))));
        Assert.Equal(DeadLetterErrorCode.DeadLetterPending, inspect.Error.Code);
        var discard = await Step("discard in window", host.DlqAsync(c => c.HandleAsync(new DiscardDeadLetter("pickers", DeadLetterTarget.Topic("orders"), letterId))));
        Assert.Equal(DeadLetterErrorCode.DeadLetterPending, discard.Error.Code);
    }

    private static async Task<T> Step<T>(string name, Task<T> task)
    {
        try
        {
            return await task.WaitAsync(TimeSpan.FromSeconds(30));
        }
        catch (TimeoutException)
        {
            throw new TimeoutException($"Step '{name}' did not finish in 30 s.");
        }
    }

    private static async Task Step(string name, Task task) => await Step(name, task.ContinueWith(t => { t.GetAwaiter().GetResult(); return true; }, TaskScheduler.Default));

    private static async Task<IReadOnlyList<GroupDelivery>> PollUntilAsync(GroupMember member)
    {
        for (var i = 0; i < 1_500; i++)
        {
            var polled = member.PollOk();
            if (polled.Count > 0)
                return polled;
            await Task.Delay(20);
        }

        throw new TimeoutException("Nothing was delivered.");
    }

    private static async Task EventuallyAsync(Func<Task<bool>> condition)
    {
        for (var i = 0; i < 1_500 && !await condition(); i++)
            await Task.Delay(20);
        Assert.True(await condition());
    }

    /// <summary>Holds the save of the first DEAD_LETTERED audit action until <see cref="Release"/>.</summary>
    private sealed class DeadLetterAuditGate : SaveChangesInterceptor
    {
        private readonly TaskCompletionSource _released = new(TaskCreationOptions.RunContinuationsAsynchronously);
        private readonly TaskCompletionSource _reached = new(TaskCreationOptions.RunContinuationsAsynchronously);

        public Task Reached => _reached.Task;

        public void Release() => _released.TrySetResult();

        public override async ValueTask<InterceptionResult<int>> SavingChangesAsync(DbContextEventData eventData, InterceptionResult<int> result, CancellationToken cancellationToken = default)
        {
            if (eventData.Context!.ChangeTracker.Entries<DeadLetterAction>().Any(e => e.State == EntityState.Added && e.Entity.ActionCode == DeadLetterCodes.DeadLettered))
            {
                _reached.TrySetResult();
                await _released.Task;
            }

            return result;
        }
    }
}
