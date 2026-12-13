using System.Net;
using System.Text;
using Crossdock.Pim.Contracts.Wire;
using Crossdock.Rpc.Tests;

namespace Crossdock.Rpc.Demo.Tests;

/// <summary>
/// The C# demo's PIM <c>ItemCatalog</c>: its server and its checks, in C# alone (arch-rpc-demo's scene 6; decisions
/// 53 and 56).
/// </summary>
public sealed class DemoTests
{
    [Fact]
    public async Task The_csharp_client_passes_every_check_against_the_csharp_server()
    {
        await using var server = await DemoServer.StartAsync(0);
        using var ch = new RpcChannel(server.Binary);
        var output = new StringWriter();
        Assert.True(await Checks.RunAsync(new ItemCatalogClient(ch), output), output.ToString());
        Assert.Equal(10, output.ToString().Split('\n', StringSplitOptions.RemoveEmptyEntries).Count(l => l.StartsWith("ok  ", StringComparison.Ordinal)));
    }

    [Fact]
    public async Task The_json_debug_mode_serves_the_item_on_http_1_1()
    {
        await using var server = await DemoServer.StartAsync(0);
        using var http = new HttpClient();
        using var r = await http.PostAsync(
            new Uri(server.Json, "/pim.ItemCatalog/convert_by_sku"),
            new StringContent("{\"sku\":\"WIDGET-12\",\"quantity\":\"37\",\"from\":\"EA\",\"to\":\"CASE\"}", Encoding.UTF8, "application/json"));
        Assert.Equal(HttpStatusCode.OK, r.StatusCode);
        Assert.Equal(
            "{\"item_id\":{\"value\":\"0190f1b2-0000-7000-8000-000000000002\"},\"sku\":\"WIDGET-12\",\"quantity\":\"37.000000\",\"from_level_role_code\":\"BASE\",\"to_level_role_code\":\"CASE\",\"converted_quantity\":\"3.083333\",\"is_whole_units\":false,\"whole_quantity\":\"3.000000\",\"remainder\":\"1.000000\"}",
            await r.Content.ReadAsStringAsync());
    }

}

/// <summary>
/// The demo's PIM <c>ItemCatalog</c> between C# and Rust, both ways. They need the Rust demo binary, so they carry the
/// trait <c>Toolchain=Rust</c>: CI runs them in the ARCH job, after it builds the binary, and the .NET job leaves them
/// out. Locally they are skipped until the binary is built.
/// </summary>
[Trait("Toolchain", "Rust")]
public sealed class DemoCrossLanguageTests
{
    [RustDemoFact]
    public async Task The_rust_client_passes_every_check_against_the_csharp_server()
    {
        await using var server = await DemoServer.StartAsync(0);
        var (exit, output) = await RustDemo.CallAsync("pim", server.Binary);
        Assert.True(exit == 0, output);
        Assert.Contains("every check passed", output);
    }

    [RustDemoFact]
    public async Task The_csharp_client_passes_every_check_against_the_rust_server()
    {
        using var server = await RustDemo.ServeAsync();
        using var ch = new RpcChannel(server.Address);
        var output = new StringWriter();
        Assert.True(await Checks.RunAsync(new ItemCatalogClient(ch), output), output.ToString());
    }
}
