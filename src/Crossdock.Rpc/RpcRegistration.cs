using Microsoft.Extensions.DependencyInjection;

namespace Crossdock.Rpc;

/// <summary>
/// What the generated <c>Add&lt;Service&gt;</c> and <c>Add&lt;Service&gt;Implementation</c> call (ARCH 8, decision 11;
/// wiki ARCH-Contract-IDL-Format, "Location transparency"): registers the service's interface as the binding table
/// says. The binding is read now, so a service with no binding fails when the host's services are registered.
/// </summary>
public static class RpcRegistration
{
    /// <summary>
    /// Registers <typeparamref name="TService"/>, scoped, as the in-process adapter (<paramref name="local"/>) or the
    /// generated client (<paramref name="client"/>) over a remote or native channel. The channel is one per host,
    /// disposed with the host's services; each scope's client sends the scope's actor and correlation ID when an
    /// <see cref="IRpcActorLink"/> is registered.
    /// </summary>
    public static IServiceCollection Add<TService>(
        IServiceCollection services, RpcBindings bindings, string serviceName,
        Func<RpcLocalTarget<TService>, RpcLocalOptions, TService> local, Func<IRpcChannel, TService> client)
        where TService : class
    {
        Func<IRpcChannel> channel;
        switch (bindings.Get(serviceName))
        {
            case RpcBinding.Local:
                var options = bindings.LocalOptions;
                services.AddScoped(sp => local(RpcLocalTarget<TService>.Scoped(sp), options));
                return services;
            case RpcBinding.Remote remote:
                channel = () => new RpcChannel(remote.Address, remote.Options);
                break;
            case RpcBinding.Native native:
                channel = bindings.NativeChannel(serviceName, native);
                break;
            default:
                throw new RpcBindingException(serviceName, $"service `{serviceName}` has a binding this host does not know");
        }

        services.AddKeyedSingleton(serviceName, (_, _) => channel());
        services.AddScoped(sp => client(Linked(sp.GetRequiredKeyedService<IRpcChannel>(serviceName), sp)));
        return services;
    }

    /// <summary>Registers <typeparamref name="TImplementation"/> as the implementation a local binding calls, one per call scope.</summary>
    public static IServiceCollection AddImplementation<TService, TImplementation>(IServiceCollection services)
        where TService : class
        where TImplementation : class, TService =>
        services.AddKeyedScoped<TService, TImplementation>(RpcLocal.ImplementationKey);

    /// <summary><paramref name="channel"/>, sending <paramref name="services"/>' actor and correlation ID when a link is registered.</summary>
    public static IRpcChannel Linked(IRpcChannel channel, IServiceProvider services) =>
        services.GetService<IRpcActorLink>() is { } link ? new RpcActorLinkedChannel(channel, link, services) : channel;
}
