using Crossdock.App;
using Crossdock.Messaging;
using Crossdock.Pim;

var builder = WebApplication.CreateBuilder(args);

builder.Services.AddErrorResponses();
builder.Services.AddOpenApi();
builder.Services.AddPimModule(builder.Configuration);
builder.Services.AddMessagingModule(builder.Configuration);

var app = builder.Build();

app.UseErrorResponses();
app.MapOpenApi();
app.MapGet("/", () => "Hello World!");
app.MapPimEndpoints();

app.Run();

// Lets WebApplicationFactory<Program> start the app in integration tests.
public partial class Program;
