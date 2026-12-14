using System.Net;
using System.Net.Http.Headers;
using System.Net.Sockets;
using System.Runtime.CompilerServices;
using System.Text;
using Crossdock.Kernel;
using Crossdock.Sample.Contracts;
using Crossdock.Sample.Contracts.Wire;
using Microsoft.AspNetCore.Builder;
using Microsoft.AspNetCore.Hosting;
using Microsoft.AspNetCore.Server.Kestrel.Core;
using Microsoft.Extensions.DependencyInjection;
using Microsoft.Extensions.Logging;

namespace Crossdock.Rpc.Tests;

/// <summary>What the handlers saw.</summary>
internal sealed class Seen
{
    private int _cancelled;

    /// <summary>Handlers whose cancellation token fired before they finished.</summary>
    public int Cancelled => Volatile.Read(ref _cancelled);

    /// <summary>The idempotency key in the metadata and in parameter 1 of <c>put</c>.</summary>
    public List<(Guid? Metadata, Guid Parameter)> Keys { get; } = [];

    /// <summary>Whether <c>find</c> saw a deadline.</summary>
    public bool Deadline { get; set; }

    /// <summary>The metadata <c>ping</c> saw.</summary>
    public RpcMetadata? Metadata { get; set; }

    /// <summary>Whether <c>ping</c> ran with strict mode's call counter on.</summary>
    public bool Strict { get; set; }

    /// <summary>What the actor link set on incoming calls' scopes (ARCH 8, decision 31).</summary>
    public List<RpcActor> Applied { get; } = [];

    public void Cancel() => Interlocked.Increment(ref _cancelled);

    private int _flaky;

    /// <summary>Counts the calls to <c>find("flaky")</c> and <c>find("down")</c> (ARCH 13); returns the new count.</summary>
    public int Flaky() => Interlocked.Increment(ref _flaky);

    public int FlakyCalls => Volatile.Read(ref _flaky);
}

/// <summary>The <c>Catalog</c> service of <c>sample.cxi</c>, as Rust's <c>tests/rpc.rs</c> serves it.</summary>
internal sealed class Shop(Seen seen) : ICatalog
{
    public const string Missing = "00000000-0000-0000-0000-000000000001";
    public const string Item = "0190f1b2-0000-7000-8000-000000000002";

    public Task<Result<Money, CatalogError>> GetAsync(Guid id, CancellationToken cancellationToken = default) =>
        Task.FromResult(id == Guid.Parse(Missing)
            ? Result<Money, CatalogError>.Failure(new CatalogError("no such item"))
            : Result<Money, CatalogError>.Success(new Money(12.5m, "EUR")));

    public async Task<Money?> FindAsync(string name, int? limit, CancellationToken cancellationToken = default)
    {
        seen.Deadline = RpcScope.Current.Deadline is not null;
        switch (name)
        {
            case "none":
                return null;
            case "panic":
                throw new InvalidOperationException("the handler gave up");
            case "slow":
                try
                {
                    await Task.Delay(TimeSpan.FromHours(1), cancellationToken);
                }
                catch (OperationCanceledException)
                {
                    seen.Cancel();
                    throw;
                }

                return null;
            case "fail":
                throw new RpcException(RpcStatus.NotFound, "no 100% match: é");
            case "busy":
                throw new RpcException(RpcStatus.Unavailable, "busy") { PushbackMs = 250 };
            case "stop":
                throw new RpcException(RpcStatus.Unavailable, "stop") { PushbackMs = -1 };
            case "flaky" when seen.Flaky() <= 2:
                throw new RpcException(RpcStatus.Unavailable, "not yet");
            case "down":
                seen.Flaky();
                throw new RpcException(RpcStatus.Unavailable, "down");
            default:
                return new Money(limit ?? 0, "USD");
        }
    }

    public Task<Result<IReadOnlyList<string>, Kind>> NamesAsync(CancellationToken cancellationToken = default) =>
        Task.FromResult(Result<IReadOnlyList<string>, Kind>.Failure(Kind.Labor));

    public Task<long> CountAsync(IReadOnlyList<string> tags, CancellationToken cancellationToken = default) =>
        Task.FromResult((long)tags.Count);

    public Task<Result<Money, CatalogError>> PutAsync(IdempotencyKey key, Money money, CancellationToken cancellationToken = default)
    {
        lock (seen.Keys)
        {
            seen.Keys.Add((RpcScope.Current.Metadata.IdempotencyKey, key.Value));
        }

        return Task.FromResult(Result<Money, CatalogError>.Success(money));
    }

    public async IAsyncEnumerable<Money> WatchAsync(string name, [EnumeratorCancellation] CancellationToken cancellationToken = default)
    {
        for (var i = 1; i <= 3; i++)
        {
            await Task.Yield();
            yield return new Money(i, name);
        }
    }

    public Task<Result<IAsyncEnumerable<Money>, CatalogError>> FollowAsync(string name, CancellationToken cancellationToken = default) =>
        Task.FromResult(name == "missing"
            ? Result<IAsyncEnumerable<Money>, CatalogError>.Failure(new CatalogError("no such list"))
            : Result<IAsyncEnumerable<Money>, CatalogError>.Success(Follow(name)));

    private static async IAsyncEnumerable<Money> Follow(string name)
    {
        await Task.Yield();
        yield return new Money(1, name);
        yield return new Money(2, name);
        if (name == "broken")
        {
            throw new RpcException(RpcStatus.Unavailable, "the list went away");
        }
    }

    public async Task<long> UploadAsync(IAsyncEnumerable<Money> items, CancellationToken cancellationToken = default)
    {
        long n = 0;
        await foreach (var _ in items.WithCancellation(cancellationToken))
        {
            n++;
        }

        return n;
    }

    public Task<Empty> PingAsync(CancellationToken cancellationToken = default)
    {
        seen.Metadata = RpcScope.Current.Metadata;
        seen.Strict = RpcScope.Current.IsStrict;
        return Task.FromResult(new Empty());
    }
}

/// <summary>
/// A Kestrel server for the <c>Catalog</c> service on two loopback ports: HTTP/2 cleartext for binary calls and
/// HTTP/1.1 for the JSON debug mode (decision 50).
/// </summary>
internal sealed class CatalogServer : IAsyncDisposable
{
    private readonly WebApplication _app;

    private CatalogServer(WebApplication app, int h2, int h1, Seen seen)
    {
        _app = app;
        H2 = new Uri($"http://127.0.0.1:{h2}");
        H1 = new Uri($"http://127.0.0.1:{h1}");
        Seen = seen;
    }

    public Uri H2 { get; }

    public Uri H1 { get; }

    public Seen Seen { get; }

    public static async Task<CatalogServer> StartAsync(
        int maxMessageBytes = WireCodec.DefaultMaxMessageBytes, bool strict = false, IRpcActorLink? link = null)
    {
        var (h2, h1) = (FreePort(), FreePort());
        var builder = WebApplication.CreateSlimBuilder();
        builder.Logging.ClearProviders();
        builder.WebHost.ConfigureKestrel(k =>
        {
            k.Listen(IPAddress.Loopback, h2, l => l.Protocols = HttpProtocols.Http2);
            k.Listen(IPAddress.Loopback, h1, l => l.Protocols = HttpProtocols.Http1);
        });
        var seen = new Seen();
        builder.Services.AddSingleton(seen);
        builder.Services.AddSingleton<ICatalog, Shop>();
        if (link is not null)
        {
            builder.Services.AddSingleton(link);
        }

        var app = builder.Build();
        app.MapCatalog(new RpcServerOptions { MaxMessageBytes = maxMessageBytes, StrictMode = strict });
        await app.StartAsync();
        return new CatalogServer(app, h2, h1, seen);
    }

    private static int FreePort()
    {
        using var l = new TcpListener(IPAddress.Loopback, 0);
        l.Start();
        return ((IPEndPoint)l.LocalEndpoint).Port;
    }

    public RpcChannel Channel() => new(H2);

    /// <summary>A raw HTTP/2 client, with prior knowledge, for requests the generated client never sends.</summary>
    public static HttpClient RawH2() => new(new SocketsHttpHandler { UseProxy = false })
    {
        DefaultRequestVersion = HttpVersion.Version20,
        DefaultVersionPolicy = HttpVersionPolicy.RequestVersionExact,
    };

    public static HttpClient RawH1() => new(new SocketsHttpHandler { UseProxy = false })
    {
        DefaultRequestVersion = HttpVersion.Version11,
        DefaultVersionPolicy = HttpVersionPolicy.RequestVersionExact,
    };

    public async Task WaitForCancelledAsync(int n)
    {
        for (var i = 0; i < 500 && Seen.Cancelled < n; i++)
        {
            await Task.Delay(10);
        }

        Assert.Equal(n, Seen.Cancelled);
    }

    public async ValueTask DisposeAsync()
    {
        await _app.StopAsync();
        await _app.DisposeAsync();
    }
}

/// <summary>
/// The generated client and dispatch over a real HTTP/2 connection to Kestrel (decision 53): the C# port of Rust's
/// <c>testing/arch-wire-compile/tests/rpc.rs</c>, with the same calls, statuses and messages.
/// </summary>
public sealed class TransportTests
{
    private const string GrpcCxw = "application/grpc+cxw";

    private static HttpRequestMessage Post(Uri baseUri, string path, string contentType, byte[] body, params (string Name, string Value)[] extra)
    {
        var req = new HttpRequestMessage(HttpMethod.Post, new Uri(baseUri, path)) { Content = new ByteArrayContent(body) };
        req.Content.Headers.ContentType = MediaTypeHeaderValue.Parse(contentType);
        req.Headers.TryAddWithoutValidation("te", "trailers");
        foreach (var (n, v) in extra)
        {
            req.Headers.TryAddWithoutValidation(n, v);
        }

        return req;
    }

    /// <summary>Sends with the client's HTTP version; a request message does not take it from the client.</summary>
    private static Task<HttpResponseMessage> Send(HttpClient c, HttpRequestMessage req)
    {
        req.Version = c.DefaultRequestVersion;
        req.VersionPolicy = c.DefaultVersionPolicy;
        return c.SendAsync(req);
    }

    /// <summary><c>grpc-status</c> from the header section (Trailers-Only) or the trailers.</summary>
    private static string? GrpcStatus(HttpResponseMessage r) =>
        r.Headers.TryGetValues("grpc-status", out var h) ? h.Single()
        : r.TrailingHeaders.TryGetValues("grpc-status", out var t) ? t.Single()
        : null;

    [Fact]
    public async Task Unary_calls_return_values_and_contract_errors()
    {
        await using var server = await CatalogServer.StartAsync();
        using var ch = server.Channel();
        var client = new CatalogClient(ch);
        Assert.Equal(new Money(12.5m, "EUR"), (await client.GetAsync(Guid.Parse(Shop.Item))).Value);
        Assert.Equal(new CatalogError("no such item"), (await client.GetAsync(Guid.Parse(Shop.Missing))).Error);
        Assert.Equal(Kind.Labor, (await client.NamesAsync()).Error);
        Assert.Equal(new Money(7, "USD"), await client.FindAsync("x", 7));
        Assert.Null(await client.FindAsync("none", null));
        Assert.Equal(2, await client.CountAsync(["a", "b"]));
        Assert.Equal(new Empty(), await client.PingAsync());

        // A status with a message that needs percent-encoding.
        var f = await Assert.ThrowsAsync<RpcException>(() => client.FindAsync("fail", null));
        Assert.Equal(RpcStatus.NotFound, f.Status);
        Assert.Equal("no 100% match: é", f.Detail);
    }

    [Fact]
    public async Task A_command_carries_its_idempotency_key()
    {
        await using var server = await CatalogServer.StartAsync();
        using var ch = server.Channel();
        var client = new CatalogClient(ch);
        var key = Guid.Parse(Shop.Item);
        var m = new Money(3, "GBP");
        Assert.Equal(m, (await client.PutAsync(new IdempotencyKey(key), m)).Value);
        Assert.Equal([(key, key)], server.Seen.Keys);
    }

    [Fact]
    public async Task Metadata_in_the_callers_scope_reaches_the_handlers_scope()
    {
        await using var server = await CatalogServer.StartAsync();
        using var ch = server.Channel();
        var client = new CatalogClient(ch);
        var sent = new RpcMetadata
        {
            TraceParent = TraceParent.Parse("00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01"),
            Identity = "svc:orders"u8.ToArray(),
            Priority = new RpcPriority(1, true),
        };
        using (RpcScope.Begin(metadata: sent))
        {
            await client.PingAsync();
        }

        var got = server.Seen.Metadata!;
        Assert.Equal(sent.TraceParent!.Text, got.TraceParent!.Text);
        Assert.Equal(sent.Identity, got.Identity);
        Assert.Equal(sent.Priority, got.Priority);
        Assert.Null(got.IdempotencyKey);
    }

    [Fact]
    [System.Diagnostics.CodeAnalysis.SuppressMessage("Crossdock.Rpc", "CXRPC001", Justification = "Starts 20 calls at once on purpose, to test that one connection runs them concurrently.")]
    public async Task Calls_run_concurrently_on_one_connection()
    {
        await using var server = await CatalogServer.StartAsync();
        using var ch = server.Channel();
        var client = new CatalogClient(ch);
        var calls = Enumerable.Range(0, 20).Select(i => client.FindAsync("x", i)).ToArray();
        var got = await Task.WhenAll(calls);
        for (var i = 0; i < 20; i++)
        {
            Assert.Equal(new Money(i, "USD"), got[i]);
        }
    }

    [Fact]
    public async Task Items_stream_both_ways()
    {
        await using var server = await CatalogServer.StartAsync();
        using var ch = server.Channel();
        var client = new CatalogClient(ch);
        Assert.Equal(
            [new Money(1, "EUR"), new Money(2, "EUR"), new Money(3, "EUR")],
            await client.WatchAsync("EUR").ToListAsync());

        // With `! E`: the head, then the items; or the contract error instead of the head.
        var follow = await client.FollowAsync("CHF");
        Assert.Equal([new Money(1, "CHF"), new Money(2, "CHF")], await follow.Value.ToListAsync());
        Assert.Equal(new CatalogError("no such list"), (await client.FollowAsync("missing")).Error);

        // A status after some items ends the stream with that status.
        var got = new List<Money>();
        var f = await Assert.ThrowsAsync<RpcException>(async () =>
        {
            await foreach (var m in (await client.FollowAsync("broken")).Value)
            {
                got.Add(m);
            }
        });
        Assert.Equal(2, got.Count);
        Assert.Equal(RpcStatus.Unavailable, f.Status);
        Assert.Equal("the list went away", f.Detail);

        // Client streaming.
        Assert.Equal(5, await client.UploadAsync(Items.Of(Enumerable.Range(0, 5).Select(i => new Money(i, "EUR")))));
        Assert.Equal(0, await client.UploadAsync(Items.None<Money>()));
    }

    [Fact]
    public async Task Deadlines_end_calls_on_both_ends()
    {
        await using var server = await CatalogServer.StartAsync();
        using var ch = server.Channel();
        var client = new CatalogClient(ch);

        // The client's deadline: the call ends with DEADLINE_EXCEEDED and the handler is cancelled.
        var started = System.Diagnostics.Stopwatch.StartNew();
        using (RpcScope.Begin(TimeSpan.FromMilliseconds(50)))
        {
            var f = await Assert.ThrowsAsync<RpcException>(() => client.FindAsync("slow", null));
            Assert.Equal(RpcStatus.DeadlineExceeded, f.Status);
        }

        Assert.True(started.Elapsed < TimeSpan.FromSeconds(5));
        Assert.True(server.Seen.Deadline);
        await server.WaitForCancelledAsync(1);

        // A deadline already past fails too.
        using (RpcScope.Begin(TimeSpan.Zero))
        {
            Assert.Equal(RpcStatus.DeadlineExceeded, (await Assert.ThrowsAsync<RpcException>(() => client.PingAsync())).Status);
        }

        // The server's own deadline, from grpc-timeout, for a client that doesn't enforce one.
        using var h2 = CatalogServer.RawH2();
        using var r = await Send(h2, Post(server.H2, "/sample.Catalog/find", GrpcCxw, Frame.Message([0x0a, 0x04, .. "slow"u8]), ("grpc-timeout", "20m")));
        Assert.Equal(HttpStatusCode.OK, r.StatusCode);
        Assert.Empty(await r.Content.ReadAsByteArrayAsync());
        Assert.Equal("4", GrpcStatus(r));
        await server.WaitForCancelledAsync(2);

        // A grpc-timeout that is not valid.
        using var bad = await Send(h2, Post(server.H2, "/sample.Catalog/ping", GrpcCxw, Frame.Message([]), ("grpc-timeout", "soon")));
        Assert.Equal("3", GrpcStatus(bad));
    }

    [Fact]
    public async Task Cancelling_a_call_cancels_the_handler()
    {
        await using var server = await CatalogServer.StartAsync();
        using var ch = server.Channel();
        var client = new CatalogClient(ch);
        using var cts = new CancellationTokenSource();
        var call = client.FindAsync("slow", null, cts.Token);
        await Task.Delay(50);
        Assert.Equal(0, server.Seen.Cancelled);
        await cts.CancelAsync();
        await Assert.ThrowsAnyAsync<OperationCanceledException>(() => call);
        await server.WaitForCancelledAsync(1);

        // The connection still serves calls.
        Assert.Equal(new Empty(), await client.PingAsync());
    }

    [Fact]
    public async Task Failures_before_a_reply_are_trailers_only()
    {
        await using var server = await CatalogServer.StartAsync(maxMessageBytes: 64);
        using var ch = server.Channel();
        var client = new CatalogClient(ch);

        // An exception is INTERNAL, and the server keeps serving.
        var f = await Assert.ThrowsAsync<RpcException>(() => client.FindAsync("panic", null));
        Assert.Equal(RpcStatus.Internal, f.Status);
        Assert.Equal("the handler threw an exception", f.Detail);
        Assert.Equal(new Empty(), await client.PingAsync());

        // A request message over the server's limit is RESOURCE_EXHAUSTED.
        var big = await Assert.ThrowsAsync<RpcException>(() => client.CountAsync([new string('x', 100)]));
        Assert.Equal(RpcStatus.ResourceExhausted, big.Status);

        // An unknown method is not mapped: ASP.NET Core's 404, which a gRPC client reads as UNIMPLEMENTED.
        using var h2 = CatalogServer.RawH2();
        using (var r = await Send(h2, Post(server.H2, "/sample.Catalog/nope", GrpcCxw, Frame.Message([]))))
        {
            Assert.Equal(HttpStatusCode.NotFound, r.StatusCode);
            Assert.Equal(RpcStatus.Unimplemented, StatusText.FromHttp((int)r.StatusCode));
        }

        // A success streams the reply, then the status in trailers.
        using var ok = await Send(h2, Post(server.H2, "/sample.Catalog/ping", GrpcCxw, Frame.Message([])));
        Assert.False(ok.Headers.Contains("grpc-status"));
        Assert.Equal(GrpcCxw, ok.Content.Headers.ContentType?.MediaType);
        var d = new Deframer(64);
        d.Push(await ok.Content.ReadAsByteArrayAsync());

        // The reply record of `ping`: field 1, the empty `Empty` record.
        Assert.Equal(new byte[] { 0x0a, 0x00 }, d.Next());
        Assert.Null(d.Next());
        Assert.Equal("0", GrpcStatus(ok));
    }

    [Fact]
    public async Task The_json_debug_mode_answers_unary_calls()
    {
        await using var server = await CatalogServer.StartAsync();
        using var h1 = CatalogServer.RawH1();

        async Task<(HttpStatusCode Status, string? Type, string Body)> Json(HttpClient c, Uri baseUri, string path, string body)
        {
            using var r = await Send(c, Post(baseUri, path, "application/json", Encoding.UTF8.GetBytes(body)));
            return (r.StatusCode, r.Content.Headers.ContentType?.MediaType, await r.Content.ReadAsStringAsync());
        }

        Assert.Equal(
            (HttpStatusCode.OK, "application/json", "{\"amount\":\"12.5000\",\"currency_code\":\"EUR\"}"),
            await Json(h1, server.H1, "/sample.Catalog/get", $"{{\"id\":\"{Shop.Item}\"}}"));

        var contract = await Json(h1, server.H1, "/sample.Catalog/get", $"{{\"id\":\"{Shop.Missing}\"}}");
        Assert.Equal((HttpStatusCode.UnprocessableEntity, "application/problem+json"), (contract.Status, contract.Type));
        Assert.EndsWith("\"code\":\"rpc-contract-error\",\"error\":{\"reason\":\"no such item\"}}", contract.Body);

        Assert.Equal((HttpStatusCode.OK, "application/json", "null"), await Json(h1, server.H1, "/sample.Catalog/find", "{\"name\":\"none\"}"));

        // A request that is not the record's JSON.
        var bad = await Json(h1, server.H1, "/sample.Catalog/get", "{\"id\":1}");
        Assert.Equal(HttpStatusCode.BadRequest, bad.Status);
        Assert.Contains("\"code\":\"rpc-invalid-argument\"", bad.Body);

        // A failure keeps its message as the detail.
        var failed = await Json(h1, server.H1, "/sample.Catalog/find", "{\"name\":\"fail\"}");
        Assert.Equal(HttpStatusCode.NotFound, failed.Status);
        Assert.Contains("\"detail\":\"no 100% match: é\",\"code\":\"rpc-not-found\"", failed.Body);

        // Streaming methods are binary only.
        Assert.Equal(HttpStatusCode.UnsupportedMediaType, (await Json(h1, server.H1, "/sample.Catalog/watch", "{\"name\":\"x\"}")).Status);

        // The JSON mode also works on HTTP/2.
        using var h2 = CatalogServer.RawH2();
        Assert.Equal((HttpStatusCode.OK, "application/json", "{}"), await Json(h2, server.H2, "/sample.Catalog/ping", "{}"));
    }

    [Fact]
    public async Task Requests_that_are_not_calls_are_refused_over_http()
    {
        await using var server = await CatalogServer.StartAsync();
        using var h1 = CatalogServer.RawH1();

        // Binary calls need HTTP/2.
        using (var r = await Send(h1, Post(server.H1, "/sample.Catalog/ping", GrpcCxw, Frame.Message([]))))
        {
            Assert.Equal(HttpStatusCode.HttpVersionNotSupported, r.StatusCode);
            Assert.Contains("\"code\":\"chassis-version-not-supported\"", await r.Content.ReadAsStringAsync());
        }

        // RPC methods are called with POST.
        using (var r = await h1.GetAsync(new Uri(server.H1, "/sample.Catalog/ping")))
        {
            Assert.Equal(HttpStatusCode.MethodNotAllowed, r.StatusCode);
            Assert.Equal("POST", string.Join(",", r.Content.Headers.Allow));
        }

        // Another gRPC subtype, or another content type on an RPC path.
        using var h2 = CatalogServer.RawH2();
        using (var r = await Send(h2, Post(server.H2, "/sample.Catalog/ping", "application/grpc+proto", Frame.Message([]))))
        {
            Assert.Equal(HttpStatusCode.UnsupportedMediaType, r.StatusCode);
        }

        using (var r = await Send(h2, Post(server.H2, "/sample.Catalog/ping", "text/plain", [])))
        {
            Assert.Equal(HttpStatusCode.UnsupportedMediaType, r.StatusCode);
        }

        // Other paths are not the RPC server's.
        using (var r = await h1.GetAsync(new Uri(server.H1, "/health")))
        {
            Assert.Equal(HttpStatusCode.NotFound, r.StatusCode);
        }
    }
}
