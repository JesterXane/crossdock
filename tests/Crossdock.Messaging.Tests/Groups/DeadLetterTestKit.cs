using System.Text;
using Crossdock.Contracts;
using Crossdock.Messaging.Data.Entities;
using Crossdock.Messaging.Groups;
using Crossdock.Messaging.Groups.DeadLetters;
using Microsoft.EntityFrameworkCore;
using Microsoft.Extensions.Time.Testing;

namespace Crossdock.Messaging.Tests.Groups;

/// <summary>Shared helpers for the MSG 5 dead-letter tests.</summary>
internal static class DeadLetterTestKit
{
    /// <summary>The operator in the dead-letter tests (a test actor, not a real person).</summary>
    public const string Operator = "ops:test-operator";

    public static byte[] KeyBytes(int key) => Encoding.UTF8.GetBytes(TopicTestKit.Key(key));

    /// <summary>Runs a dead-letter command in its own scope (like one request) with the operator as the actor.</summary>
    public static async Task<Result<T, DeadLetterError>> DlqAsync<T>(
        this MessagingTestHost host, Func<DeadLetterCommands, Task<Result<T, DeadLetterError>>> action, string actor = Operator)
        where T : notnull
    {
        await using var scope = host.Scope(actor);
        return await action(scope.Get<DeadLetterCommands>());
    }

    public static async Task<T> DlqOkAsync<T>(this MessagingTestHost host, Func<DeadLetterCommands, Task<Result<T, DeadLetterError>>> action, string actor = Operator)
        where T : notnull
    {
        var result = await host.DlqAsync(action, actor);
        Assert.True(result.IsSuccess, result.IsFailure ? $"{result.Error.Code}: {result.Error.Message}" : null);
        return result.Value;
    }

    public static Task<IReadOnlyList<DeadLetter>> LettersAsync(this MessagingTestHost host, string group, string topic, DeadLetterFilter? filter = null, bool includeResolved = false) =>
        host.DlqOkAsync(c => c.HandleAsync(new ListDeadLetters(group, DeadLetterTarget.Topic(topic), filter, includeResolved)));

    public static Task<Redriven> RedriveAsync(this MessagingTestHost host, string group, string topic, DeadLetterFilter filter) =>
        host.DlqOkAsync(c => c.HandleAsync(new RedriveDeadLetters(group, DeadLetterTarget.Topic(topic), filter)));

    /// <summary>The audit actions of a group, oldest first.</summary>
    public static async Task<List<DeadLetterAction>> ActionsAsync(this MessagingTestHost host)
    {
        await using var scope = host.Scope();
        return [.. (await scope.Db().DeadLetterActions.AsNoTracking().ToListAsync()).OrderBy(a => a.Id)];
    }

    /// <summary>
    /// A consumer that fails the poisoned messages (a nack with <paramref name="reason"/>) and acks every other one. Each round
    /// polls once, handles what it got, then moves the clock on by <paramref name="stepMs"/>.
    /// </summary>
    public static async Task<Consumed> ConsumeAsync(
        this GroupMember member, FakeTimeProvider time, Func<GroupDelivery, bool> poisoned, int rounds, int stepMs = 500, string reason = "cannot parse",
        Func<GroupDelivery, string>? reasonOf = null)
    {
        var consumed = new Consumed();
        for (var round = 0; round < rounds; round++)
        {
            foreach (var delivery in member.PollOk())
            {
                if (poisoned(delivery))
                {
                    consumed.Failed.Add((delivery, time.GetUtcNow()));
                    var nacked = await member.NackAsync(delivery, reason: reasonOf?.Invoke(delivery) ?? reason);
                    Assert.True(nacked.IsSuccess, nacked.IsFailure ? nacked.Error.Message : null);
                }
                else
                {
                    consumed.Processed.Add((delivery, time.GetUtcNow()));
                    await member.AckOkAsync([delivery]);
                }
            }

            time.Advance(TimeSpan.FromMilliseconds(stepMs));
        }

        return consumed;
    }

    internal sealed class Consumed
    {
        public List<(GroupDelivery Delivery, DateTimeOffset At)> Processed { get; } = [];

        public List<(GroupDelivery Delivery, DateTimeOffset At)> Failed { get; } = [];

        public List<GroupDelivery> ProcessedDeliveries => [.. Processed.Select(p => p.Delivery)];
    }
}
