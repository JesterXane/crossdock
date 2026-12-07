using Crossdock.Contracts;
using Crossdock.Messaging.Data.Entities;
using Crossdock.Messaging.Groups;
using Crossdock.Messaging.Groups.Replay;
using Crossdock.Messaging.Groups.Shadows;
using Microsoft.EntityFrameworkCore;

namespace Crossdock.Messaging.Tests.Groups;

/// <summary>Shared helpers for the MSG 6 replay and shadow tests.</summary>
internal static class ReplayTestKit
{
    /// <summary>The operator in the replay tests (a test actor, not a real person).</summary>
    public const string Operator = "ops:replay-operator";

    public static async Task<Result<GroupRewound, ReplayError>> RewindAsync(this MessagingTestHost host, RewindGroup command, string actor = Operator)
    {
        await using var scope = host.Scope(actor);
        return await scope.Get<ReplayCommands>().HandleAsync(command);
    }

    public static async Task<GroupRewound> RewindOkAsync(this MessagingTestHost host, string group, string topic, RewindTo to, string actor = Operator)
    {
        var result = await host.RewindAsync(new RewindGroup(group, new SubscriptionTarget.Topic(topic), to), actor);
        Assert.True(result.IsSuccess, result.IsFailure ? $"{result.Error.Code}: {result.Error.Message}" : null);
        return result.Value;
    }

    public static async Task<Result<T, ShadowError>> ShadowAsync<T>(this MessagingTestHost host, Func<ShadowCommands, Task<Result<T, ShadowError>>> action, string actor = Operator)
        where T : notnull
    {
        await using var scope = host.Scope(actor);
        return await action(scope.Get<ShadowCommands>());
    }

    public static async Task<T> ShadowOkAsync<T>(this MessagingTestHost host, Func<ShadowCommands, Task<Result<T, ShadowError>>> action, string actor = Operator)
        where T : notnull
    {
        var result = await host.ShadowAsync(action, actor);
        Assert.True(result.IsSuccess, result.IsFailure ? $"{result.Error.Code}: {result.Error.Message}" : null);
        return result.Value;
    }

    /// <summary>The group actions (MSG 6 audit), oldest first.</summary>
    public static async Task<List<GroupAction>> GroupActionsAsync(this MessagingTestHost host)
    {
        await using var scope = host.Scope();
        return [.. (await scope.Db().GroupActions.AsNoTracking().ToListAsync()).OrderBy(a => a.Id)];
    }

    /// <summary>Runs a query against the database in a scope of its own.</summary>
    public static async Task<T> DbAsync<T>(this MessagingTestHost host, Func<Data.MessagingDbContext, Task<T>> query)
    {
        await using var scope = host.Scope();
        return await query(scope.Db());
    }
}
