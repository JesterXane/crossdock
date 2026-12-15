using Crossdock.Rpc;
using Microsoft.Extensions.DependencyInjection;

namespace Crossdock.Infrastructure.ChangeLog;

/// <summary>
/// The RPC actor link over the scoped <see cref="ActorContext"/> (ARCH 8, decisions 13 and 31): an outgoing call sends
/// the caller's actor and correlation ID, and an incoming call sets them on its own scope, so the change log a callee
/// writes names the caller's actor and groups its rows under the caller's correlation ID.
/// </summary>
public sealed class ActorContextRpcLink : IRpcActorLink
{
    public RpcActor Read(IServiceProvider services) =>
        services.GetService<ActorContext>() is { } c ? new RpcActor(c.Actor, c.CorrelationId) : default;

    public void Apply(IServiceProvider services, RpcActor actor)
    {
        if (services.GetService<ActorContext>() is not { } c)
        {
            return;
        }

        if (actor.Actor is { } a && !string.IsNullOrWhiteSpace(a))
        {
            c.Set(a, string.IsNullOrWhiteSpace(actor.CorrelationId) ? null : actor.CorrelationId);
        }
        else if (actor.CorrelationId is { } id && !string.IsNullOrWhiteSpace(id))
        {
            c.SetCorrelationId(id);
        }
    }
}
