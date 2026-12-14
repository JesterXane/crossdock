using Crossdock.Resilience;
using Crossdock.Wire.Events;
using Crossdock.Wire.Requests;
using Crossdock.Eventing.Inbox;
using Crossdock.Eventing.Outbox;
using Crossdock.Infrastructure.ChangeLog;
using Microsoft.EntityFrameworkCore;
using Microsoft.Extensions.Configuration;
using Microsoft.Extensions.DependencyInjection;
using Microsoft.Extensions.DependencyInjection.Extensions;

namespace Crossdock.Eventing;

/// <summary>
/// MSG 9: registers a module's outbox and event handlers. The broker side (<see cref="IEventPublisher"/> and
/// <see cref="IEventSubscriber"/>) is registered by the Messaging module.
/// </summary>
public static class EventingServiceCollectionExtensions
{
    /// <summary>
    /// The module's outbox: the scoped <see cref="OutboxWriter{TContext}"/>, the commit signal (an interceptor added to
    /// <typeparamref name="TContext"/>'s options) and the hosted <see cref="OutboxDispatcher{TContext}"/>. Its events are
    /// published to the exchange <c>&lt;module&gt;.events</c>. Options are read from <c>&lt;module&gt;:Outbox:*</c>.
    /// </summary>
    public static IServiceCollection AddOutbox<TContext>(this IServiceCollection services, string moduleName)
        where TContext : ChangeLoggedDbContext
    {
        EventingSettings.ThrowIfInvalidName(moduleName, "module name");
        AddShared(services);
        services.AddSingleton(sp => new OutboxDispatcherSettings<TContext>(OutboxOptions.From(moduleName, sp.GetService<IConfiguration>())));
        services.AddSingleton<OutboxSignal<TContext>>();
        services.AddSingleton<OutboxCommitInterceptor<TContext>>();
        services.ConfigureDbContext<TContext>((sp, options) => options.AddInterceptors(sp.GetRequiredService<OutboxCommitInterceptor<TContext>>()));
        services.AddScoped<OutboxWriter<TContext>>();
        services.AddHostedService<OutboxDispatcher<TContext>>();
        return services;
    }

    /// <summary>
    /// An event handler of the module: <typeparamref name="THandler"/> (scoped) and its hosted
    /// <see cref="InboxHandlerRunner{TContext, TEvent, THandler}"/>, which reads <typeparamref name="TEvent"/> from
    /// <paramref name="sourceModule"/>'s exchange. Options are read from <c>&lt;module&gt;:Inbox:*</c>. A handler is registered
    /// once: a second handler with the same module and handler name (it would share the first one's queue, consumer group and
    /// inbox key), or the same handler class for the same event again, is refused here.
    /// </summary>
    public static IServiceCollection AddEventHandler<TContext, TEvent, THandler>(this IServiceCollection services, string moduleName, string sourceModule)
        where TContext : ChangeLoggedDbContext
        where TEvent : class, IEvent
        where THandler : class, IEventHandler<TEvent>
    {
        EventingSettings.ThrowIfInvalidName(moduleName, "module name");
        EventingSettings.ThrowIfInvalidName(sourceModule, "source module name");
        EventingSettings.ThrowIfInvalidName(THandler.HandlerName, $"handler name of {typeof(THandler).Name}");
        EventHandlerRegistrations.Of(services).Add(moduleName, THandler.HandlerName, typeof(TEvent), typeof(THandler));
        AddShared(services);
        services.TryAddScoped<THandler>();
        services.AddSingleton(sp => new InboxHandlerSettings<TEvent, THandler>(InboxOptions.From(moduleName, sp.GetService<IConfiguration>()), sourceModule));
        services.AddHostedService<InboxHandlerRunner<TContext, TEvent, THandler>>();
        return services;
    }

    /// <summary>The dependency name of the broker's resilience pipeline, which every outbox of the process shares (ARCH 13).</summary>
    internal const string BrokerDependency = "messaging";

    private static void AddShared(IServiceCollection services)
    {
        services.AddChangeLog();
        services.TryAddKeyedSingleton(BrokerDependency, (sp, _) =>
            new ResilienceDependency(BrokerDependency, Policies.OutboxPublish, sp.GetService<TimeProvider>() ?? TimeProvider.System));
        services.TryAddSingleton<IEventingProbe, NoEventingProbe>();
    }
}

/// <summary>The event handlers registered in one service collection, so a duplicate is refused at registration.</summary>
internal sealed class EventHandlerRegistrations
{
    private readonly Dictionary<(string Module, string Handler), Type> _byName = [];
    private readonly Dictionary<(Type Event, Type Handler), string> _byType = [];

    /// <summary>The collection's registrations (added to it, as an instance, on first use).</summary>
    public static EventHandlerRegistrations Of(IServiceCollection services)
    {
        if (services.FirstOrDefault(d => d.ServiceType == typeof(EventHandlerRegistrations))?.ImplementationInstance is EventHandlerRegistrations existing)
            return existing;
        var created = new EventHandlerRegistrations();
        services.AddSingleton(created);
        return created;
    }

    public void Add(string module, string handlerName, Type eventType, Type handlerType)
    {
        lock (_byName)
        {
            if (_byName.TryGetValue((module, handlerName), out var first))
                throw new InvalidOperationException(
                    $"Handler '{module}.{handlerName}' is already registered ({first.Name}); {handlerType.Name} for {eventType.Name} would share its queue, consumer group and inbox key. Give each handler its own HandlerName, and one handler class one event type.");
            if (_byType.TryGetValue((eventType, handlerType), out var firstModule))
                throw new InvalidOperationException(
                    $"{handlerType.Name} already handles {eventType.Name} in module '{firstModule}'; a handler class belongs to one module.");
            _byName[(module, handlerName)] = handlerType;
            _byType[(eventType, handlerType)] = module;
        }
    }
}
