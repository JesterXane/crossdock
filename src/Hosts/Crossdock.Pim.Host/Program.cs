using Crossdock.Infrastructure.Hosting;
using Crossdock.Pim;
using Crossdock.Pim.Contracts.Wire;

// The PIM host (ARCH 9): the HTTP API under /api/pim/v1, its OpenAPI document at /api/pim/openapi/v1.json, and the
// ItemCatalog service over rpc/1 (ARCH 7). The unit's data folder holds the PIM database.
var builder = ModuleHost.CreateBuilder("pim", args, data =>
[
    new("ConnectionStrings:" + PimModule.ConnectionStringName, $"Data Source={Path.Combine(data, "pim.db")}"),
]);
builder.Services.AddPimModule(builder.Configuration);

var app = builder.Build();
app.UseModuleHost("/api/pim");
app.MapPimEndpoints();
app.MapItemCatalog();
app.Run();

// Lets WebApplicationFactory<Program> start the host in integration tests.
public partial class Program;
