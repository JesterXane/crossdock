using Crossdock.Infrastructure.ChangeLog;
using Crossdock.Rpc;
using Microsoft.Extensions.DependencyInjection;

namespace Crossdock.Tests.ChangeLog;

/// <summary>The RPC actor link over <see cref="ActorContext"/> (ARCH 8, decisions 13 and 31).</summary>
public sealed class ActorContextRpcLinkTests
{
    private static ServiceProvider Services() => new ServiceCollection().AddChangeLog().BuildServiceProvider();

    [Fact]
    public void AddChangeLog_registers_the_link()
    {
        using var sp = Services();
        Assert.IsType<ActorContextRpcLink>(sp.GetRequiredService<IRpcActorLink>());
    }

    [Fact]
    public void An_outgoing_call_reads_the_scopes_actor_and_correlation_id()
    {
        using var sp = Services();
        using var scope = sp.CreateScope();
        var link = sp.GetRequiredService<IRpcActorLink>();
        var ctx = scope.ServiceProvider.GetRequiredService<ActorContext>();
        Assert.Equal(new RpcActor(null, ctx.CorrelationId), link.Read(scope.ServiceProvider));
        ctx.Set("ops@example", "corr-1");
        Assert.Equal(new RpcActor("ops@example", "corr-1"), link.Read(scope.ServiceProvider));
    }

    [Fact]
    public void An_incoming_call_sets_them_on_its_own_scope()
    {
        using var sp = Services();
        var link = sp.GetRequiredService<IRpcActorLink>();
        using var a = sp.CreateScope();
        using var b = sp.CreateScope();
        link.Apply(a.ServiceProvider, new RpcActor("ops@example", "corr-1"));
        var ca = a.ServiceProvider.GetRequiredService<ActorContext>();
        Assert.Equal(("ops@example", "corr-1"), (ca.Actor, ca.CorrelationId));
        Assert.Null(b.ServiceProvider.GetRequiredService<ActorContext>().Actor);

        // A correlation ID without an actor continues the correlation and keeps the scope's actor.
        using var c = sp.CreateScope();
        var cc = c.ServiceProvider.GetRequiredService<ActorContext>();
        cc.Set("job");
        link.Apply(c.ServiceProvider, new RpcActor(null, "corr-2"));
        Assert.Equal(("job", "corr-2"), (cc.Actor, cc.CorrelationId));
    }
}
