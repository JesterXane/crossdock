using System.Net;
using System.Net.Http.Json;
using System.Text.Json;
using Crossdock.Pim.Contracts;
using Crossdock.Pim.Http;
using Crossdock.Kernel;
using Microsoft.AspNetCore.Hosting;
using Microsoft.AspNetCore.Mvc.Testing;

namespace Crossdock.Pim.Tests;

/// <summary>Starts the real PIM host (src/Hosts/Crossdock.Pim.Host) on a temporary database file; startup migrates it and loads the seed.</summary>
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

    // The v1 JSON writes ItemId as a bare UUID (decision 44); the client reads it with the same converter.
    private static readonly JsonSerializerOptions Json = new(JsonSerializerDefaults.Web) { Converters = { new ItemIdJsonConverter() } };

    [Fact]
    public async Task The_20_seed_items_load_at_startup_and_page_through_the_API()
    {
        var all = new List<Item>();
        var url = $"{Items}?limit=8";
        var pages = 0;
        while (true)
        {
            var page = await _client.GetFromJsonAsync<Page<Item>>(url, Json);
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
        var page = await _client.GetFromJsonAsync<Page<Item>>(Items, Json);

        Assert.Equal(20, page!.Items.Count);
        Assert.Null(page.NextCursor);
    }

    [Fact]
    public async Task Get_by_id_and_by_SKU_return_the_same_item()
    {
        var bySku = await _client.GetFromJsonAsync<Item>($"{Items}/by-sku/FB-3001", Json);
        var byId = await _client.GetFromJsonAsync<Item>($"{Items}/{bySku!.Id.Value}", Json);

        Assert.Equal("FB-3001", byId!.Sku);
        Assert.Equal(["BASE", "INNER", "CASE", "PALLET"], byId.PackLevels.Select(l => l.LevelRoleCode));
    }

    [Fact]
    public async Task Item_ids_stay_bare_UUID_strings_in_the_v1_JSON()
    {
        using var item = JsonDocument.Parse(await _client.GetStringAsync($"{Items}/by-sku/HK-1001"));
        var id = item.RootElement.GetProperty("id");
        Assert.Equal(JsonValueKind.String, id.ValueKind);
        Assert.True(Guid.TryParse(id.GetString(), out _));

        using var conversion = JsonDocument.Parse(await _client.GetStringAsync($"{Items}/by-sku/HK-1001/conversions?qty=3&from=CASE&to=EA"));
        Assert.Equal(id.GetString(), conversion.RootElement.GetProperty("itemId").GetString());
    }

    [Fact]
    public async Task Converting_3_cases_of_a_12_pack_returns_36_each()
    {
        var item = await _client.GetFromJsonAsync<Item>($"{Items}/by-sku/HK-1001", Json);

        var byId = await _client.GetFromJsonAsync<ConversionResult>($"{Items}/{item!.Id.Value}/conversions?qty=3&from=CASE&to=EA", Json);
        var bySku = await _client.GetFromJsonAsync<ConversionResult>($"{Items}/by-sku/HK-1001/conversions?qty=3&from=CASE&to=EA", Json);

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
        var document = await _client.GetStringAsync("/api/pim/openapi/v1.json");

        Assert.Contains("/api/pim/v1/items/{id}/conversions", document);
        Assert.Contains("/api/pim/v1/items/by-sku/{sku}", document);
    }
}
