using Crossdock.Infrastructure.Hosting;

// The Simulation host (ARCH 9). The simulation module has no service code yet; its host already runs as its own process, with
// health endpoints, so the topology has every unit from the start.
var builder = ModuleHost.CreateBuilder("simulation", args);

var app = builder.Build();
app.UseModuleHost(route: null);
app.Run();
