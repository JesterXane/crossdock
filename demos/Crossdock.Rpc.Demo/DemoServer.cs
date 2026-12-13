using System.Net;
using Crossdock.Pim.Contracts;
using Crossdock.Pim.Contracts.Wire;
using Microsoft.AspNetCore.Builder;
using Microsoft.AspNetCore.Hosting;
using Microsoft.AspNetCore.Server.Kestrel.Core;
using Microsoft.Extensions.DependencyInjection;
using Microsoft.Extensions.Logging;

namespace Crossdock.Rpc.Demo;

/// <summary>
/// PIM's <c>ItemCatalog</c> on Kestrel (decision 50): binary calls on an HTTP/2 cleartext port, and the JSON debug
/// mode on an HTTP/1.1 port as well.
/// </summary>
public sealed class DemoServer : IAsyncDisposable
{
    private readonly WebApplication _app;

    private DemoServer(WebApplication app, Uri binary, Uri json)
    {
        _app = app;
        Binary = binary;
        Json = json;
    }

    /// <summary>The HTTP/2 cleartext port's address: binary and JSON calls.</summary>
    public Uri Binary { get; }

    /// <summary>The HTTP/1.1 port's address: JSON calls.</summary>
    public Uri Json { get; }

    /// <summary>Starts on 127.0.0.1: HTTP/2 on <paramref name="port"/> and HTTP/1.1 on the next port, or ports the system picks for 0.</summary>
    public static async Task<DemoServer> StartAsync(int port)
    {
        var builder = WebApplication.CreateSlimBuilder();
        builder.Logging.ClearProviders();
        ListenOptions? h2 = null;
        ListenOptions? h1 = null;
        builder.WebHost.ConfigureKestrel(k =>
        {
            k.Listen(IPAddress.Loopback, port, l =>
            {
                l.Protocols = HttpProtocols.Http2;
                h2 = l;
            });
            k.Listen(IPAddress.Loopback, port == 0 ? 0 : port + 1, l =>
            {
                l.Protocols = HttpProtocols.Http1;
                h1 = l;
            });
        });
        builder.Services.AddSingleton<IItemCatalog, DemoCatalog>();
        var app = builder.Build();
        app.MapItemCatalog();
        await app.StartAsync();
        return new DemoServer(app, new Uri($"http://127.0.0.1:{h2!.IPEndPoint!.Port}"), new Uri($"http://127.0.0.1:{h1!.IPEndPoint!.Port}"));
    }

    public async ValueTask DisposeAsync()
    {
        await _app.StopAsync();
        await _app.DisposeAsync();
    }
}
