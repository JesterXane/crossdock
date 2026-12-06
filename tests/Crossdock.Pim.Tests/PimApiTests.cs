using System.Net;
using System.Net.Http.Json;
using System.Text.Json;
using Crossdock.Contracts.Pim;
using Microsoft.AspNetCore.Hosting;
using Microsoft.AspNetCore.Mvc.Testing;

namespace Crossdock.Pim.Tests;

/// <summary>Starts the real app (Crossdock.App) on a temporary database file; startup migrates it and loads the seed.</summary>
public sealed class PimApiFactory : WebApplicationFactory<Program>
{
    public string DatabasePath { get; } = TempDatabase.NewPath();

    // The app also starts the Messaging module; keep its log directory out of the source tree.
    private string MessagingDirectory { get; } = Path.Combine(Path.GetTempPath(), $"crossdock-pim-test-messaging-{Guid.NewGuid():N}");

    protected override void ConfigureWebHost(IWebHostBuilder builder)
    {
        builder.UseSetting($"ConnectionStrings:{PimModule.ConnectionStringName}", $"Data Source={DatabasePath};Pooling=False");
        builder.UseSetting("Messaging:DataDirectory", MessagingDirectory);
    }

    public override async ValueTask DisposeAsync()
    {
        await base.DisposeAsync();
        TempDatabase.Delete(DatabasePath);
        if (Directory.Exists(MessagingDirectory))
            Directory.Delete(MessagingDirectory, recursive: true);
    }
}

public class PimApiTests(PimApiFactory factory) : IClassFixture<PimApiFactory>
{
    private const string Items = "/api/pim/v1/items";
    private readonly HttpClient _client = factory.CreateClient();

    [Fact]
    public async Task The_20_seed_items_load_at_startup_and_page_through_the_API()
    {
        var all = new List<ItemDto>();
        var url = $"{Items}?limit=8";
        var pages = 0;
        while (true)
        {
            var page = await _client.GetFromJsonAsync<ItemPageDto>(url);
            all.AddRange(page!.Items);
            pages++;
            if (page.NextCursor is null)
                break;
            url = $"{Items}?limit=8&cursor={Uri.EscapeDataString(page.NextCursor)}";
        }

        Assert.Equal(3, pages);
        Assert.Equal(20, all.Count);
        Assert.Equal(20, all.Select(i => i.Sku).Distinct().Count());
        Assert.True(File.Exists(factory.DatabasePath));
    }

    [Fact]
    public async Task The_default_page_size_is_100_so_one_page_holds_all_20()
    {
        var page = await _client.GetFromJsonAsync<ItemPageDto>(Items);

        Assert.Equal(20, page!.Items.Count);
        Assert.Null(page.NextCursor);
    }

    [Fact]
    public async Task Get_by_id_and_by_SKU_return_the_same_item()
    {
        var bySku = await _client.GetFromJsonAsync<ItemDto>($"{Items}/by-sku/FB-3001");
        var byId = await _client.GetFromJsonAsync<ItemDto>($"{Items}/{bySku!.Id}");

        Assert.Equal("FB-3001", byId!.Sku);
        Assert.Equal(["BASE", "INNER", "CASE", "PALLET"], byId.PackLevels.Select(l => l.LevelRoleCode));
    }

    [Fact]
    public async Task Converting_3_cases_of_a_12_pack_returns_36_each()
    {
        var item = await _client.GetFromJsonAsync<ItemDto>($"{Items}/by-sku/HK-1001");

        var byId = await _client.GetFromJsonAsync<ConversionResult>($"{Items}/{item!.Id}/conversions?qty=3&from=CASE&to=EA");
        var bySku = await _client.GetFromJsonAsync<ConversionResult>($"{Items}/by-sku/HK-1001/conversions?qty=3&from=CASE&to=EA");

        Assert.Equal(36m, byId!.ConvertedQuantity);
        Assert.Equal(byId, bySku);
    }

    [Theory]
    [InlineData(Items + "?limit=1001", 400, "InvalidLimit")]
    [InlineData(Items + "?limit=abc", 400, "InvalidLimit")]
    [InlineData(Items + "?cursor=%21%21", 400, "InvalidCursor")]
    [InlineData(Items + "/not-a-guid", 400, "InvalidItemId")]
    [InlineData(Items + "/0198f0e2-0000-7000-8000-000000000999", 404, "ItemNotFound")]
    [InlineData(Items + "/by-sku/NOPE", 404, "ItemNotFound")]
    [InlineData(Items + "/by-sku/HK-1001/conversions?qty=1&from=XCS&to=EA", 400, "UnknownUnit")]
    [InlineData(Items + "/by-sku/HK-1004/conversions?qty=1&from=CASE&to=EA", 422, "UnitNotSupportedByItem")]
    [InlineData(Items + "/by-sku/HK-1001/conversions?qty=abc&from=CASE&to=EA", 400, "InvalidQuantity")]
    [InlineData(Items + "/by-sku/HK-1001/conversions?from=CASE&to=EA", 400, "InvalidQuantity")]
    [InlineData(Items + "/by-sku/NOPE/conversions?qty=1&from=CASE&to=EA", 404, "ItemNotFound")]
    public async Task Every_failure_is_Problem_Details_with_a_typed_code(string url, int status, string code)
    {
        var response = await _client.GetAsync(url);

        Assert.Equal((HttpStatusCode)status, response.StatusCode);
        Assert.Equal("application/problem+json", response.Content.Headers.ContentType?.MediaType);
        using var problem = JsonDocument.Parse(await response.Content.ReadAsStringAsync());
        Assert.Equal(code, problem.RootElement.GetProperty("code").GetString());
        Assert.Equal(status, problem.RootElement.GetProperty("status").GetInt32());
        Assert.False(string.IsNullOrWhiteSpace(problem.RootElement.GetProperty("detail").GetString()));
        Assert.False(string.IsNullOrWhiteSpace(problem.RootElement.GetProperty("traceId").GetString()));
    }

    [Fact]
    public async Task The_OpenAPI_document_lists_the_PIM_endpoints()
    {
        var document = await _client.GetStringAsync("/openapi/v1.json");

        Assert.Contains("/api/pim/v1/items/{id}/conversions", document);
        Assert.Contains("/api/pim/v1/items/by-sku/{sku}", document);
    }
}
