using Crossdock.Rpc;
using Microsoft.Extensions.DependencyInjection;
using Microsoft.Extensions.DependencyInjection.Extensions;

namespace Crossdock.Infrastructure.ChangeLog;

public static class ChangeLogServiceCollectionExtensions
{
    /// <summary>
    /// Registers the scoped actor context, the change-log interceptor and the RPC actor link (ARCH 8, decision 31), so
    /// calls carry the actor and correlation ID both ways. Safe to call from every module.
    /// </summary>
    public static IServiceCollection AddChangeLog(this IServiceCollection services)
    {
        services.TryAddSingleton(TimeProvider.System);
        services.TryAddScoped<ActorContext>();
        services.TryAddScoped<IActorContext>(sp => sp.GetRequiredService<ActorContext>());
        services.TryAddScoped<ChangeLogInterceptor>();
        services.TryAddSingleton<IRpcActorLink, ActorContextRpcLink>();
        return services;
    }
}
