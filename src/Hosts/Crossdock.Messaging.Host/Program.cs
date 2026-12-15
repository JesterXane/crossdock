using Crossdock.Infrastructure.Hosting;
using Crossdock.Messaging;

// The Messaging host (ARCH 9): the broker. The unit's data folder holds its metadata database and its segment logs.
var builder = ModuleHost.CreateBuilder("messaging", args, data =>
[
    new("ConnectionStrings:" + MessagingModule.ConnectionStringName, $"Data Source={Path.Combine(data, "messaging.db")}"),
    new("Messaging:DataDirectory", Path.Combine(data, "segments")),
]);
builder.Services.AddMessagingModule(builder.Configuration);

var app = builder.Build();
app.UseModuleHost(route: null);
app.Run();

// Lets WebApplicationFactory<Program> start the host in integration tests.
public partial class Program;
