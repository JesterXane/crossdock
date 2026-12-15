using Microsoft.Extensions.DependencyInjection;

namespace Crossdock.Rpc;

/// <summary>
/// The actor and correlation ID a call carries (wiki ARCH-RPC-Format, revision 1.1: the <c>crossdock-actor</c> and
/// <c>crossdock-correlation-id</c> fields). Either may be null.
/// </summary>
public readonly record struct RpcActor(string? Actor, string? CorrelationId)
{
    /// <summary>Whether neither is set.</summary>
    public bool IsEmpty => Actor is null && CorrelationId is null;
}

/// <summary>
/// The link between the call context and the app's own actor context (ARCH 8, decisions 13 and 31). The RPC layer
/// knows no change log: the app registers one implementation (Crossdock.Infrastructure's, over its
/// <c>ActorContext</c>) in its services.
/// </summary>
/// <remarks>
/// Outgoing calls: a client made by <c>Add&lt;Service&gt;</c>, and the in-process adapter, read the caller's actor
/// and correlation ID from the caller's services with <see cref="Read"/>, and send them when the
/// <see cref="RpcScope"/> in force carries none. Incoming calls: the server binding, and the in-process adapter, give
/// the call's actor and correlation ID to <see cref="Apply"/> on the call's own services (ASP.NET Core's per-request
/// scope, or the adapter's per-call scope) before the handler runs.
/// </remarks>
public interface IRpcActorLink
{
    /// <summary>The actor and correlation ID of the code that owns <paramref name="services"/>.</summary>
    RpcActor Read(IServiceProvider services);

    /// <summary>Sets an incoming call's actor and correlation ID on its own services. Not called when both are null.</summary>
    void Apply(IServiceProvider services, RpcActor actor);
}

/// <summary>The helpers the server binding, the in-process adapter and the generated registration use.</summary>
public static class RpcActorLinks
{
    /// <summary>
    /// The metadata to send: <paramref name="metadata"/>, with the actor and correlation ID read from
    /// <paramref name="services"/> filled in where it has none. The metadata in force always wins.
    /// </summary>
    public static RpcMetadata Outgoing(RpcMetadata metadata, IRpcActorLink? link, IServiceProvider services)
    {
        if (link is null || (metadata.Actor is not null && metadata.CorrelationId is not null))
        {
            return metadata;
        }

        var read = link.Read(services);
        if (read.IsEmpty)
        {
            return metadata;
        }

        return metadata with
        {
            Actor = metadata.Actor ?? Valid(read.Actor),
            CorrelationId = metadata.CorrelationId ?? Valid(read.CorrelationId),
        };
    }

    /// <summary>Gives an incoming call's actor and correlation ID to the link registered in <paramref name="services"/>, if any.</summary>
    public static void Incoming(RpcMetadata metadata, IServiceProvider services)
    {
        var actor = new RpcActor(metadata.Actor, metadata.CorrelationId);
        if (!actor.IsEmpty && services.GetService<IRpcActorLink>() is { } link)
        {
            link.Apply(services, actor);
        }
    }

    /// <summary>A value only when it can be sent as a context string (at most 1 KiB of visible ASCII and spaces).</summary>
    private static string? Valid(string? value) =>
        value is not null && RpcMetadata.ContextStringText(value) is not null ? value : null;
}

/// <summary>
/// A channel that sends its owner's actor and correlation ID (decision 31): what <c>Add&lt;Service&gt;</c> wraps a
/// remote or native channel in, for each scope that resolves the client.
/// </summary>
public sealed class RpcActorLinkedChannel(IRpcChannel inner, IRpcActorLink link, IServiceProvider services) : IRpcChannel
{
    public ValueTask<IRpcCall> StartAsync(CallStart start, CancellationToken cancellationToken)
    {
        var current = RpcScope.Current.Metadata;
        var m = RpcActorLinks.Outgoing(current, link, services);
        if (ReferenceEquals(m, current))
        {
            return inner.StartAsync(start, cancellationToken);
        }

        // The channel reads the scope before its first await, so the scope only needs to last for this call.
        using (RpcScope.Begin(metadata: m))
        {
            return inner.StartAsync(start, cancellationToken);
        }
    }
}
