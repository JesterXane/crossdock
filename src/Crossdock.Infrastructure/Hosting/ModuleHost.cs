using System.Net;
using Crossdock.Topology;
using Microsoft.AspNetCore.Builder;
using Microsoft.AspNetCore.Hosting;
using Microsoft.AspNetCore.Http;
using Microsoft.AspNetCore.Routing;
using Microsoft.AspNetCore.Server.Kestrel.Core;
using Microsoft.Extensions.Configuration;
using Microsoft.Extensions.DependencyInjection;
using Microsoft.Extensions.Hosting;

namespace Crossdock.Infrastructure.Hosting;

/// <summary>
/// What every module host shares (ARCH 9, JAM-676, decisions 10, 26, 27 and 29): its unit's plan from the topology
/// manifest, HTTP/2 with prior knowledge only on the plan's address, the data folder mapped to the module's settings,
/// error responses, the OpenAPI document under the module's route, and the chassis's health endpoints.
/// </summary>
public static class ModuleHost
{
    /// <summary>
    /// A builder for the host of <paramref name="service"/>. When <see cref="TopologyPlan.TopologyVariable"/> is set,
    /// the unit's plan is read (and registered as a singleton), Kestrel listens on its address only, and
    /// <paramref name="dataSettings"/> turns its data folder into configuration. Without it, ASP.NET Core's own
    /// configuration applies, as under <c>dotnet run</c> and in tests.
    /// </summary>
    /// <exception cref="TopologyException">The manifest is refused, or names another unit than <paramref name="service"/>.</exception>
    public static WebApplicationBuilder CreateBuilder(
        string service,
        string[] args,
        Func<string, IEnumerable<KeyValuePair<string, string?>>>? dataSettings = null)
    {
        var builder = WebApplication.CreateBuilder(args);
        if (!string.IsNullOrEmpty(Environment.GetEnvironmentVariable(TopologyPlan.TopologyVariable)))
        {
            var plan = TopologyPlan.FromEnvironment();
            if (plan.Unit != service)
            {
                throw new TopologyException($"{TopologyPlan.UnitVariable} is {plan.Unit}, but this is the {service} host");
            }
            builder.Services.AddSingleton(plan);
            var endpoint = Endpoint(plan.Listen);
            builder.WebHost.ConfigureKestrel(k => k.Listen(endpoint, l => l.Protocols = HttpProtocols.Http2));
            if (plan.Data is { } data && dataSettings is not null)
            {
                Directory.CreateDirectory(data);
                builder.Configuration.AddInMemoryCollection(dataSettings(data));
            }
        }
        builder.Services.AddErrorResponses();
        builder.Services.AddOpenApi();
        return builder;
    }

    /// <summary>
    /// Error responses, the OpenAPI document at <c>&lt;route&gt;/openapi/v1.json</c> (none when <paramref name="route"/>
    /// is null), <c>/health/live</c> and <c>/health/ready</c> (wiki ARCH-Chassis-HTTP-Format, "Liveness" and "Readiness").
    /// </summary>
    public static WebApplication UseModuleHost(this WebApplication app, string? route)
    {
        app.UseErrorResponses();
        if (route is not null)
        {
            app.MapOpenApi(route + "/openapi/{documentName}.json");
        }
        MapHealth(app, app.Lifetime);
        return app;
    }

    private static void MapHealth(IEndpointRouteBuilder endpoints, IHostApplicationLifetime lifetime)
    {
        endpoints.MapGet("/health/live", () => Results.Text("""{"status":"live"}""", "application/json"));
        endpoints.MapGet("/health/ready", () =>
        {
            var started = lifetime.ApplicationStarted.IsCancellationRequested;
            var stopping = lifetime.ApplicationStopping.IsCancellationRequested;
            var body = started && !stopping
                ? """{"status":"ready","checks":[{"name":"startup","ready":true}]}"""
                : started
                    ? """{"status":"not-ready","checks":[{"name":"startup","ready":true},{"name":"shutdown","ready":false}]}"""
                    : """{"status":"not-ready","checks":[{"name":"startup","ready":false}]}""";
            return Results.Text(body, "application/json", statusCode: started && !stopping ? 200 : 503);
        });
    }

    /// <summary>The endpoint of a plan address: an IPv4 address, a bracketed IPv6 address or a DNS name, and a port.</summary>
    public static IPEndPoint Endpoint(string address)
    {
        var colon = address.LastIndexOf(':');
        var host = address[..colon].Trim('[', ']');
        var port = int.Parse(address[(colon + 1)..], System.Globalization.CultureInfo.InvariantCulture);
        if (!IPAddress.TryParse(host, out var ip))
        {
            ip = Dns.GetHostAddresses(host).FirstOrDefault()
                ?? throw new TopologyException($"{host} resolves to no address");
        }
        return new IPEndPoint(ip, port);
    }
}
