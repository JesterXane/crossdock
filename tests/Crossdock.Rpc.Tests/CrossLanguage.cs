using Crossdock.Kernel;
using Crossdock.Sample.Contracts;
using Crossdock.Sample.Contracts.Wire;

namespace Crossdock.Rpc.Tests;

/// <summary>
/// The sample <c>Catalog</c> between languages (decision 53): the Rust demo's generated client calls the C# server,
/// and the C# generated client calls the Rust demo's server, over real HTTP/2 connections. They need the Rust demo
/// binary, so they carry the trait <c>Toolchain=Rust</c>: CI runs them in the ARCH job, after it builds the binary,
/// and the .NET job leaves them out. Locally they are skipped until the binary is built.
/// </summary>
[Trait("Toolchain", "Rust")]
public sealed class CrossLanguageTests
{
    [RustDemoFact]
    public async Task The_rust_client_calls_the_csharp_server()
    {
        await using var server = await CatalogServer.StartAsync();
        var (exit, output) = await RustDemo.CallAsync("sample", server.H2);
        Assert.True(exit == 0, output);
        Assert.Contains("every check passed", output);
        Assert.DoesNotContain("FAIL", output);
    }

    [RustDemoFact]
    public async Task The_csharp_client_calls_the_rust_server()
    {
        using var server = await RustDemo.ServeAsync();
        using var ch = new RpcChannel(server.Address);
        var client = new CatalogClient(ch);

        Assert.Equal(new Money(12.5m, "EUR"), (await client.GetAsync(Guid.Parse(Shop.Item))).Value);
        Assert.Equal(new CatalogError("no such item"), (await client.GetAsync(Guid.Parse(Shop.Missing))).Error);
        Assert.Equal(Kind.Labor, (await client.NamesAsync()).Error);
        Assert.Equal(new Money(7, "USD"), await client.FindAsync("x", 7));
        Assert.Null(await client.FindAsync("none", null));
        Assert.Equal(2, await client.CountAsync(["a", "b"]));
        Assert.Equal(new Empty(), await client.PingAsync());
        var key = Guid.Parse(Shop.Item);
        Assert.Equal(new Money(3, "GBP"), (await client.PutAsync(new IdempotencyKey(key), new Money(3, "GBP"))).Value);

        var f = await Assert.ThrowsAsync<RpcException>(() => client.FindAsync("fail", null));
        Assert.Equal((RpcStatus.NotFound, "no 100% match: é"), (f.Status, f.Detail));

        // A Rust handler that panics is INTERNAL, as a C# handler that throws is.
        f = await Assert.ThrowsAsync<RpcException>(() => client.FindAsync("panic", null));
        Assert.Equal((RpcStatus.Internal, "the handler panicked"), (f.Status, f.Detail));

        Assert.Equal(
            [new Money(1, "EUR"), new Money(2, "EUR"), new Money(3, "EUR")],
            await client.WatchAsync("EUR").ToListAsync());
        Assert.Equal([new Money(1, "CHF"), new Money(2, "CHF")], await (await client.FollowAsync("CHF")).Value.ToListAsync());
        Assert.Equal(new CatalogError("no such list"), (await client.FollowAsync("missing")).Error);
        var got = new List<Money>();
        f = await Assert.ThrowsAsync<RpcException>(async () =>
        {
            await foreach (var m in (await client.FollowAsync("broken")).Value)
            {
                got.Add(m);
            }
        });
        Assert.Equal((2, RpcStatus.Unavailable, "the list went away"), (got.Count, f.Status, f.Detail));
        Assert.Equal(5, await client.UploadAsync(Items.Of(Enumerable.Range(0, 5).Select(i => new Money(i, "EUR")))));

        // The caller's deadline reaches the Rust server as grpc-timeout.
        using (RpcScope.Begin(TimeSpan.FromMilliseconds(100)))
        {
            f = await Assert.ThrowsAsync<RpcException>(() => client.FindAsync("slow", null));
            Assert.Equal(RpcStatus.DeadlineExceeded, f.Status);
        }

        // A cancelled call, and the connection still serves calls.
        using var cts = new CancellationTokenSource(TimeSpan.FromMilliseconds(100));
        await Assert.ThrowsAnyAsync<OperationCanceledException>(() => client.FindAsync("slow", null, cts.Token));
        Assert.Equal(new Empty(), await client.PingAsync());
    }

    [RustDemoFact]
    public async Task The_rust_servers_json_debug_mode_answers_the_csharp_problem_shape()
    {
        using var server = await RustDemo.ServeAsync();
        using var http = new HttpClient();
        using var r = await http.PostAsync(
            new Uri(server.Address, "/sample.Catalog/get"),
            new StringContent($"{{\"id\":\"{Shop.Missing}\"}}", System.Text.Encoding.UTF8, "application/json"));
        Assert.Equal(System.Net.HttpStatusCode.UnprocessableEntity, r.StatusCode);
        var body = await r.Content.ReadAsStringAsync();

        // The same problem document the C# binding renders for the same contract error.
        var (status, json) = RpcProblems.Contract(Json.Parse("{\"reason\":\"no such item\"}"u8, 64, 1 << 20));
        Assert.Equal(422, status);
        Assert.Equal(json, body);
    }
}
