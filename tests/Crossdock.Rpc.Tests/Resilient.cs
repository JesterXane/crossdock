using Crossdock.Kernel;
using Crossdock.Resilience;
using Crossdock.Sample.Contracts.Wire;

namespace Crossdock.Rpc.Tests;

/// <summary>
/// ARCH 13 (JAM-680): rpc/1 revision 1.2's retry pushback in C# (the pushback-* golden cases, and the trailer over
/// Kestrel), and <see cref="ResilientRpcChannel"/> around a real <see cref="RpcChannel"/>: retries on UNAVAILABLE,
/// the server's pushback, a client stream sent again, and the breaker's rejections without a request.
/// </summary>
public sealed class ResilientTests
{
    private static string Dir => Repo.GoldenDir;

    [Fact]
    public void Revision_1_2_pushback_cases_read_and_write_as_in_rust()
    {
        var cases = Directory.GetFiles(Dir, "pushback-*.trailers");
        Assert.Equal(11, cases.Length);
        foreach (var t in cases)
        {
            var name = Path.GetFileNameWithoutExtension(t);
            var field = File.ReadAllLines(t)
                .Select(l => l.StartsWith(RetryPushback.Field + ": ", StringComparison.Ordinal) ? l[(RetryPushback.Field.Length + 2)..] : null)
                .FirstOrDefault(v => v is not null);
            var read = field is null ? "" : RetryPushback.Read(field) is var ms and >= 0 ? $"wait {ms}\n" : "no-retry\n";
            Assert.Equal(File.ReadAllText(Path.ChangeExtension(t, ".pushback")), read);
            if (name.StartsWith("pushback-write-", StringComparison.Ordinal))
                Assert.Equal(field, RetryPushback.Write(RetryPushback.Read(field!)));
        }
    }

    [Fact]
    public async Task A_handlers_pushback_reaches_the_client()
    {
        await using var server = await CatalogServer.StartAsync();
        var client = new CatalogClient(server.Channel());
        var e = await Assert.ThrowsAsync<RpcException>(() => client.FindAsync("busy", null));
        Assert.Equal((RpcStatus.Unavailable, 250), (e.Status, e.PushbackMs));
        e = await Assert.ThrowsAsync<RpcException>(() => client.FindAsync("stop", null));
        Assert.Equal(-1, e.PushbackMs);
        e = await Assert.ThrowsAsync<RpcException>(() => client.FindAsync("fail", null));
        Assert.Equal((RpcStatus.NotFound, (int?)null), (e.Status, e.PushbackMs));
    }

    private static readonly ResiliencePolicy Retries = new()
    {
        Name = "retries",
        AttemptTimeoutMs = 5_000,
        Retry = new RetryStage(3, 10, 100, 200),
    };

    [Fact]
    public async Task Unavailable_is_retried_and_other_statuses_are_not()
    {
        await using var server = await CatalogServer.StartAsync();
        var dep = new ResilienceDependency("catalog", Retries, seed: 7);
        var client = new CatalogClient(new ResilientRpcChannel(server.Channel(), dep));
        Assert.Equal(new Money(0, "USD"), await client.FindAsync("flaky", null));
        Assert.Equal(3, server.Seen.FlakyCalls);
        Assert.Equal(2, dep.Counts.Retried);

        var e = await Assert.ThrowsAsync<RpcException>(() => client.FindAsync("fail", null));
        Assert.Equal(RpcStatus.NotFound, e.Status);
        Assert.Equal("no 100% match: é", e.Detail);
        Assert.Equal(2, dep.Counts.Retried);

        // A pushback of -1 stops retries; 250 is waited out.
        e = await Assert.ThrowsAsync<RpcException>(() => client.FindAsync("stop", null));
        Assert.Equal(RpcStatus.Unavailable, e.Status);
        Assert.Equal(2, dep.Counts.Retried);
        var started = System.Diagnostics.Stopwatch.StartNew();
        await Assert.ThrowsAsync<RpcException>(() => client.FindAsync("busy", null));
        Assert.True(started.ElapsedMilliseconds >= 2 * 250, $"{started.ElapsedMilliseconds} ms for 3 attempts with 250 ms waits");
        Assert.Equal(4, dep.Counts.Retried);
    }

    [Fact]
    public async Task A_client_stream_is_sent_again_on_a_retry()
    {
        await using var server = await CatalogServer.StartAsync();
        var dep = new ResilienceDependency("catalog", Retries, seed: 7);
        var flaky = new FlakyOnce(server.Channel());
        var client = new CatalogClient(new ResilientRpcChannel(flaky, dep));
        Assert.Equal(3, await client.UploadAsync(Items()));
        Assert.Equal(2, flaky.Starts);

        static async IAsyncEnumerable<Money> Items()
        {
            for (var i = 1; i <= 3; i++)
            {
                await Task.Yield();
                yield return new Money(i, "EUR");
            }
        }
    }

    [Fact]
    public async Task An_open_breaker_rejects_without_a_request()
    {
        await using var server = await CatalogServer.StartAsync();
        var policy = new ResiliencePolicy
        {
            Name = "breaker",
            Breaker = new BreakerStage(BreakerWindow.Count(2), 2, 50, 100, 60_000, 60_000, 1),
        };
        var dep = new ResilienceDependency("catalog", policy, seed: 7);
        var client = new CatalogClient(new ResilientRpcChannel(server.Channel(), dep));
        await Assert.ThrowsAsync<RpcException>(() => client.FindAsync("down", null));
        await Assert.ThrowsAsync<RpcException>(() => client.FindAsync("down", null));
        Assert.Equal(BreakerState.Open, dep.BreakerState);
        var e = await Assert.ThrowsAsync<RpcException>(() => client.FindAsync("down", null));
        Assert.Equal(RpcStatus.Unavailable, e.Status);
        Assert.StartsWith("breaker-open", e.Detail);
        Assert.Equal(2, server.Seen.FlakyCalls);
    }

    /// <summary>A channel whose first call fails with UNAVAILABLE after reading everything the client sent.</summary>
    private sealed class FlakyOnce(IRpcChannel inner) : IRpcChannel
    {
        private int _starts;

        public int Starts => _starts;

        public async ValueTask<IRpcCall> StartAsync(CallStart start, CancellationToken cancellationToken)
        {
            var call = await inner.StartAsync(start, cancellationToken);
            return Interlocked.Increment(ref _starts) == 1 ? new Failing(call) : call;
        }

        private sealed class Failing(IRpcCall call) : IRpcCall
        {
            public ValueTask SendAsync(ReadOnlyMemory<byte> message, CancellationToken cancellationToken) => ValueTask.CompletedTask;

            public ValueTask CloseAsync(CancellationToken cancellationToken) => ValueTask.CompletedTask;

            public ValueTask<byte[]?> ReceiveAsync(CancellationToken cancellationToken) =>
                ValueTask.FromException<byte[]?>(new RpcException(RpcStatus.Unavailable, "dropped"));

            public ValueTask DisposeAsync() => call.DisposeAsync();
        }
    }
}
