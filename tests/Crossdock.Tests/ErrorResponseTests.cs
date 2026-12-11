using System.Net;
using System.Text.Json;
using Crossdock.Kernel;
using Crossdock.Pim.Contracts;
using Microsoft.AspNetCore.Hosting;
using Microsoft.AspNetCore.Mvc.Testing;
using Microsoft.AspNetCore.TestHost;
using Microsoft.Extensions.DependencyInjection;
using CatalogError = Crossdock.Kernel.Error<Crossdock.Pim.Contracts.CatalogErrorCode>;
using ConversionError = Crossdock.Kernel.Error<Crossdock.Pim.Contracts.ConversionErrorCode>;

namespace Crossdock.Tests;

/// <summary>
/// The app on a temporary database, with a test-only item catalog that throws, so an unhandled exception can be forced
/// from inside a real module endpoint. Nothing here is registered in production code.
/// </summary>
public sealed class ErrorResponseFactory : WebApplicationFactory<Program>
{
    public const string SecretMessage = "secret-detail-that-must-not-leak";

    private readonly string _databasePath = ModuleDbContexts.TempDatabasePath();
    private readonly string _messagingDirectory = Path.Combine(Path.GetTempPath(), $"crossdock-rules-messaging-{Guid.NewGuid():N}");

    protected override void ConfigureWebHost(IWebHostBuilder builder)
    {
        builder.UseSetting("ConnectionStrings:Crossdock", $"Data Source={_databasePath};Pooling=False");
        builder.UseSetting("Messaging:DataDirectory", _messagingDirectory);
        builder.ConfigureTestServices(services => services.AddScoped<IItemCatalog, ThrowingCatalog>());
    }

    public override async ValueTask DisposeAsync()
    {
        await base.DisposeAsync();
        ModuleDbContexts.DeleteDatabase(_databasePath);
        if (Directory.Exists(_messagingDirectory))
            Directory.Delete(_messagingDirectory, recursive: true);
    }

    private sealed class ThrowingCatalog : IItemCatalog
    {
        public Task<Result<Item, CatalogError>> GetByIdAsync(ItemId id, CancellationToken cancellationToken = default) => throw Boom();

        public Task<Result<Item, CatalogError>> GetBySkuAsync(string sku, CancellationToken cancellationToken = default) => throw Boom();

        public Task<Result<ItemBatch, CatalogError>> GetManyBySkuAsync(IReadOnlyList<string> skus, CancellationToken cancellationToken = default) => throw Boom();

        public Task<Result<Page<Item>, CatalogError>> ListItemsAsync(string? cursor, int limit, CancellationToken cancellationToken = default) => throw Boom();

        public Task<Result<ConversionResult, ConversionError>> ConvertAsync(
            ItemId itemId, decimal quantity, string from, string to, CancellationToken cancellationToken = default) => throw Boom();

        public Task<Result<ConversionResult, ConversionError>> ConvertBySkuAsync(
            string sku, decimal quantity, string from, string to, CancellationToken cancellationToken = default) => throw Boom();

        private static InvalidOperationException Boom() => new(SecretMessage);
    }
}

/// <summary>Every error from the app is Problem Details with a code and a trace ID, and never exposes internals.</summary>
public class ErrorResponseTests(ErrorResponseFactory factory) : IClassFixture<ErrorResponseFactory>
{
    private readonly HttpClient _client = factory.CreateClient();

    [Fact]
    public async Task An_unknown_route_is_Problem_Details_with_code_RouteNotFound()
    {
        var problem = await ProblemAsync("/no/such/route", HttpStatusCode.NotFound);

        Assert.Equal("RouteNotFound", problem.GetProperty("code").GetString());
    }

    [Fact]
    public async Task An_unhandled_exception_is_a_500_InternalError_without_internals()
    {
        var (problem, body) = await ProblemWithBodyAsync("/api/pim/v1/items/by-sku/HK-1001", HttpStatusCode.InternalServerError);

        Assert.Equal("InternalError", problem.GetProperty("code").GetString());
        Assert.DoesNotContain(ErrorResponseFactory.SecretMessage, body, StringComparison.Ordinal);
        Assert.DoesNotContain("InvalidOperationException", body, StringComparison.Ordinal);
        Assert.DoesNotContain(" at ", body, StringComparison.Ordinal);
        Assert.False(problem.TryGetProperty("exception", out _));
    }

    private async Task<JsonElement> ProblemAsync(string url, HttpStatusCode status) => (await ProblemWithBodyAsync(url, status)).Problem;

    private async Task<(JsonElement Problem, string Body)> ProblemWithBodyAsync(string url, HttpStatusCode status)
    {
        var response = await _client.GetAsync(url);
        var body = await response.Content.ReadAsStringAsync();

        Assert.Equal(status, response.StatusCode);
        Assert.Equal("application/problem+json", response.Content.Headers.ContentType?.MediaType);
        var problem = JsonDocument.Parse(body).RootElement.Clone();
        Assert.Equal((int)status, problem.GetProperty("status").GetInt32());
        Assert.False(string.IsNullOrWhiteSpace(problem.GetProperty("traceId").GetString()));
        return (problem, body);
    }
}
