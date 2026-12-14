using Crossdock.Infrastructure.Hosting;

// The Partners host (ARCH 9). The partners module has no service code yet; its host already runs as its own process, with
// health endpoints, so the topology has every unit from the start.
var builder = ModuleHost.CreateBuilder("partners", args);

var app = builder.Build();
app.UseModuleHost(route: null);
app.Run();
