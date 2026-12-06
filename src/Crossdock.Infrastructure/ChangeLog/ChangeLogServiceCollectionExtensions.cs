using Microsoft.Extensions.DependencyInjection;
using Microsoft.Extensions.DependencyInjection.Extensions;

namespace Crossdock.Infrastructure.ChangeLog;

public static class ChangeLogServiceCollectionExtensions
{
    /// <summary>Registers the scoped actor context and the change-log interceptor. Safe to call from every module.</summary>
    public static IServiceCollection AddChangeLog(this IServiceCollection services)
    {
        services.TryAddSingleton(TimeProvider.System);
        services.TryAddScoped<ActorContext>();
        services.TryAddScoped<IActorContext>(sp => sp.GetRequiredService<ActorContext>());
        services.TryAddScoped<ChangeLogInterceptor>();
        return services;
    }
}
