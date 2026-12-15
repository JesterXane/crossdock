using System.Runtime.CompilerServices;
using Crossdock.Kernel;
using Crossdock.Sample.Contracts;
using Crossdock.Sample.Contracts.Wire;

namespace Crossdock.Rpc.Tests;

/// <summary>Where the repository's files are, found from the test's output folder.</summary>
internal static class Repo
{
    public static string Root { get; } = Find();

    /// <summary>The rpc/v1 golden files (wiki ARCH-RPC-Format, "Golden files").</summary>
    public static string GoldenDir => Path.Combine(Root, "arch", "crates", "arch-wire", "golden", "rpc", "v1");

    private static string Find()
    {
        for (var d = new DirectoryInfo(AppContext.BaseDirectory); d is not null; d = d.Parent)
        {
            if (File.Exists(Path.Combine(d.FullName, "Crossdock.slnx")))
            {
                return d.FullName;
            }
        }

        throw new InvalidOperationException("Crossdock.slnx not found above the test's folder");
    }

    /// <summary>A text file without its final line breaks.</summary>
    public static string Text(string path) => File.ReadAllText(path).TrimEnd('\n');

    /// <summary>The stems of the golden files with extension <paramref name="ext"/>, sorted.</summary>
    public static IEnumerable<string> Stems(string ext) =>
        Directory.GetFiles(GoldenDir, "*." + ext).Select(Path.GetFileNameWithoutExtension).Order(StringComparer.Ordinal)!;
}

/// <summary>
/// A record or request codec of the generated C#, by the head of its value files (<c>sample.Scalars</c>,
/// <c>sample.Catalog.get()</c>).
/// </summary>
internal interface ICase
{
    /// <summary>cxw → value → cxw, value → JSON, and JSON → value → cxw; null when they all match.</summary>
    string? RoundTrip(byte[] cxw, string? json);

    WireCode? RefuseCxw(byte[] b);

    WireCode? RefuseJson(string text);

    /// <summary>Reads <paramref name="b"/> and writes it again.</summary>
    byte[] Rewrite(byte[] b);
}

internal sealed class Case<T>(IRecordCodec<T> codec) : ICase
{
    public string? RoundTrip(byte[] cxw, string? json)
    {
        var v = WireCodec.Decode(codec, cxw);
        var again = WireCodec.Encode(codec, v);
        if (!again.AsSpan().SequenceEqual(cxw))
        {
            return $"cxw differs: {Convert.ToHexString(again)}";
        }

        if (json is not null)
        {
            var written = WireCodec.EncodeJson(codec, v);
            if (written != json)
            {
                return $"JSON differs: {written}";
            }

            var back = WireCodec.DecodeJson(codec, System.Text.Encoding.UTF8.GetBytes(json));
            if (!WireCodec.Encode(codec, back).AsSpan().SequenceEqual(cxw))
            {
                return "the JSON reads back to another value";
            }
        }

        return null;
    }

    public WireCode? RefuseCxw(byte[] b)
    {
        try
        {
            WireCodec.Decode(codec, b);
            return null;
        }
        catch (WireException e)
        {
            return e.Code;
        }
    }

    public WireCode? RefuseJson(string text)
    {
        try
        {
            WireCodec.DecodeJson(codec, System.Text.Encoding.UTF8.GetBytes(text));
            return null;
        }
        catch (WireException e)
        {
            return e.Code;
        }
    }

    public byte[] Rewrite(byte[] b) => WireCodec.Encode(codec, WireCodec.Decode(codec, b));
}

/// <summary>A channel whose every call answers with the given messages, then OK.</summary>
internal sealed class Answer(params byte[][] messages) : IRpcChannel
{
    public ValueTask<IRpcCall> StartAsync(CallStart start, CancellationToken cancellationToken) =>
        ValueTask.FromResult<IRpcCall>(new Replies(new Queue<byte[]>(messages)));

    private sealed class Replies(Queue<byte[]> queue) : IRpcCall
    {
        public ValueTask SendAsync(ReadOnlyMemory<byte> message, CancellationToken cancellationToken) => ValueTask.CompletedTask;

        public ValueTask CloseAsync(CancellationToken cancellationToken) => ValueTask.CompletedTask;

        public ValueTask<byte[]?> ReceiveAsync(CancellationToken cancellationToken) =>
            ValueTask.FromResult(queue.TryDequeue(out var m) ? m : null);

        public ValueTask DisposeAsync() => ValueTask.CompletedTask;
    }
}

/// <summary>A call that holds one request message and keeps what the dispatch sends.</summary>
internal sealed class Capture(byte[] request) : IRpcCall
{
    private byte[]? _request = request;

    public List<byte[]> Sent { get; } = [];

    public ValueTask SendAsync(ReadOnlyMemory<byte> message, CancellationToken cancellationToken)
    {
        Sent.Add(message.ToArray());
        return ValueTask.CompletedTask;
    }

    public ValueTask CloseAsync(CancellationToken cancellationToken) => ValueTask.CompletedTask;

    public ValueTask<byte[]?> ReceiveAsync(CancellationToken cancellationToken)
    {
        var m = _request;
        _request = null;
        return ValueTask.FromResult(m);
    }

    public ValueTask DisposeAsync() => ValueTask.CompletedTask;
}

/// <summary>A service that returns the values it was given.</summary>
internal sealed class Replay : ICatalog
{
    public Result<Money, CatalogError>? Get { get; set; }

    public Money? Find { get; set; }

    public Result<IReadOnlyList<string>, Kind>? Names { get; set; }

    public long Count { get; set; }

    public Result<IAsyncEnumerable<Money>, CatalogError>? Follow { get; set; }

    public Empty? Ping { get; set; }

    public Task<Result<Money, CatalogError>> GetAsync(Guid id, CancellationToken cancellationToken = default) => Task.FromResult(Get!);

    public Task<Money?> FindAsync(string name, int? limit, CancellationToken cancellationToken = default) => Task.FromResult(Find);

    public Task<Result<IReadOnlyList<string>, Kind>> NamesAsync(CancellationToken cancellationToken = default) => Task.FromResult(Names!);

    public Task<long> CountAsync(IReadOnlyList<string> tags, CancellationToken cancellationToken = default) => Task.FromResult(Count);

    public Task<Result<Money, CatalogError>> PutAsync(IdempotencyKey key, Money money, CancellationToken cancellationToken = default) =>
        Task.FromResult(Result<Money, CatalogError>.Success(money));

    public IAsyncEnumerable<Money> WatchAsync(string name, CancellationToken cancellationToken = default) => Items.None<Money>();

    public Task<Result<IAsyncEnumerable<Money>, CatalogError>> FollowAsync(string name, CancellationToken cancellationToken = default) =>
        Task.FromResult(Follow!);

    public async Task<long> UploadAsync(IAsyncEnumerable<Money> items, CancellationToken cancellationToken = default)
    {
        long n = 0;
        await foreach (var _ in items.WithCancellation(cancellationToken))
        {
            n++;
        }

        return n;
    }

    public Task<Empty> PingAsync(CancellationToken cancellationToken = default) => Task.FromResult(Ping!);
}

internal static class Items
{
    public static async IAsyncEnumerable<T> None<T>([EnumeratorCancellation] CancellationToken ct = default)
    {
        await Task.CompletedTask;
        ct.ThrowIfCancellationRequested();
        yield break;
    }

    public static async IAsyncEnumerable<T> Of<T>(IEnumerable<T> items, [EnumeratorCancellation] CancellationToken ct = default)
    {
        foreach (var i in items)
        {
            await Task.Yield();
            ct.ThrowIfCancellationRequested();
            yield return i;
        }
    }
}

/// <summary>
/// Every rpc/v1 golden file through the generated C# (decision 53), as <c>testing/arch-wire-compile</c> runs them
/// through the generated Rust: records and requests through their generated codecs, replies through the generated
/// client and dispatch. The bytes and JSON must equal the golden files, and each <c>bad-</c> input must be refused
/// with its code.
/// </summary>
public sealed class GoldenTests
{
    private static readonly Guid NoId = Guid.Empty;

    private static ICase? CaseOf(string head) => head switch
    {
        "sample.Scalars" => new Case<Scalars>(ScalarsCodec.Instance),
        "sample.Optionals" => new Case<Optionals>(OptionalsCodec.Instance),
        "sample.Collections" => new Case<Collections>(CollectionsCodec.Instance),
        "sample.Tree" => new Case<Tree>(TreeCodec.Instance),
        "sample.Holder" => new Case<Holder>(HolderCodec.Instance),
        "sample.Empty" => new Case<Empty>(EmptyCodec.Instance),
        "sample.Catalog.get()" => new Case<CatalogGetRequest>(CatalogGetRequestCodec.Instance),
        "sample.Catalog.find()" => new Case<CatalogFindRequest>(CatalogFindRequestCodec.Instance),
        "sample.Catalog.names()" => new Case<CatalogNamesRequest>(CatalogNamesRequestCodec.Instance),
        "sample.Catalog.count()" => new Case<CatalogCountRequest>(CatalogCountRequestCodec.Instance),
        "sample.Catalog.put()" => new Case<CatalogPutRequest>(CatalogPutRequestCodec.Instance),
        "sample.Catalog.watch()" => new Case<CatalogWatchRequest>(CatalogWatchRequestCodec.Instance),
        "sample.Catalog.follow()" => new Case<CatalogFollowRequest>(CatalogFollowRequestCodec.Instance),
        "sample.Catalog.ping()" => new Case<CatalogPingRequest>(CatalogPingRequestCodec.Instance),
        _ => null,
    };

    /// <summary>A value file's head: <c>sample.Scalars</c>, <c>sample.Catalog.get()</c> or <c>sample.Catalog.get -&gt;</c>.</summary>
    private static string HeadOf(string value)
    {
        var arrow = value.IndexOf(" -> ", StringComparison.Ordinal);
        if (arrow >= 0)
        {
            return value[..arrow] + " ->";
        }

        var paren = value.IndexOf('(');
        if (paren >= 0)
        {
            return value[..paren] + "()";
        }

        var space = value.IndexOf(' ');
        return space >= 0 ? value[..space] : value;
    }

    /// <summary><c>sample.Catalog.get -&gt;</c> → <c>get</c>.</summary>
    private static string? ReplyMethod(string head) =>
        head.StartsWith("sample.Catalog.", StringComparison.Ordinal) && head.EndsWith(" ->", StringComparison.Ordinal)
            ? head["sample.Catalog.".Length..^" ->".Length]
            : null;

    /// <summary>
    /// Reads a reply through the client, serves the value back through the dispatch, and gives what it sent and its
    /// JSON. Throws the client's <see cref="RpcException"/>.
    /// </summary>
    private static async Task<(List<byte[]> Sent, string? Json)> ReplyAsync(string method, byte[] cxw)
    {
        var client = new CatalogClient(new Answer(cxw));
        var r = new Replay();
        int index;
        byte[] req;
        string? jsonReq;
        switch (method)
        {
            case "get":
                r.Get = await client.GetAsync(NoId);
                (index, req, jsonReq) = (0, WireCodec.Encode(CatalogGetRequestCodec.Instance, new CatalogGetRequest(NoId)), """{"id":"00000000-0000-0000-0000-000000000000"}""");
                break;
            case "find":
                r.Find = await client.FindAsync("", null);
                (index, req, jsonReq) = (1, WireCodec.Encode(CatalogFindRequestCodec.Instance, new CatalogFindRequest("", null)), """{"name":""}""");
                break;
            case "names":
                r.Names = await client.NamesAsync();
                (index, req, jsonReq) = (2, WireCodec.Encode(CatalogNamesRequestCodec.Instance, new CatalogNamesRequest()), "{}");
                break;
            case "count":
                r.Count = await client.CountAsync([]);
                (index, req, jsonReq) = (3, WireCodec.Encode(CatalogCountRequestCodec.Instance, new CatalogCountRequest([])), """{"tags":[]}""");
                break;
            case "follow":
                var f = await client.FollowAsync("");
                r.Follow = f.IsSuccess ? Result<IAsyncEnumerable<Money>, CatalogError>.Success(Items.None<Money>()) : f;
                (index, req, jsonReq) = (6, WireCodec.Encode(CatalogFollowRequestCodec.Instance, new CatalogFollowRequest("")), null);
                break;
            case "ping":
                r.Ping = await client.PingAsync();
                (index, req, jsonReq) = (8, WireCodec.Encode(CatalogPingRequestCodec.Instance, new CatalogPingRequest()), "{}");
                break;
            default:
                throw new InvalidOperationException($"no reply case for method `{method}`");
        }

        var call = new Capture(req);
        await CatalogDispatch.Instance.CallAsync(r, index, call, CancellationToken.None);
        string? json = null;
        if (jsonReq is not null)
        {
            var outcome = await CatalogDispatch.Instance.CallJsonAsync(r, index, System.Text.Encoding.UTF8.GetBytes(jsonReq), CancellationToken.None);
            Assert.Null(outcome.Failed);
            json = outcome.Value?.ToText();
        }

        return (call.Sent, json);
    }

    /// <summary>The code inside a client's failure detail: <c>the reply: bad-reply: …</c>.</summary>
    private static WireCode? FailureCode(RpcException f)
    {
        var colon = f.Detail.IndexOf(": ", StringComparison.Ordinal);
        if (colon < 0)
        {
            return null;
        }

        var rest = f.Detail[(colon + 2)..];
        var end = rest.IndexOf(':');
        return end < 0 ? null : WireCodes.Parse(rest[..end]);
    }

    [Fact]
    public async Task Every_value_case_round_trips_through_the_generated_code()
    {
        var n = 0;
        foreach (var stem in Repo.Stems("value"))
        {
            var b = Path.Combine(Repo.GoldenDir, stem);
            var head = HeadOf(Repo.Text(b + ".value"));
            var cxw = File.ReadAllBytes(b + ".cxw");
            var json = File.Exists(b + ".json") ? Repo.Text(b + ".json") : null;
            if (ReplyMethod(head) is { } m)
            {
                var (sent, written) = await ReplyAsync(m, cxw);
                Assert.True(sent.Count == 1 && sent[0].AsSpan().SequenceEqual(cxw), $"{stem}: what the dispatch sends");
                Assert.True(json == written, $"{stem}: the JSON debug mode's reply is {written}, not {json}");
            }
            else
            {
                var c = CaseOf(head) ?? throw new InvalidOperationException($"{stem}: no codec for `{head}`");
                Assert.True(c.RoundTrip(cxw, json) is null, $"{stem}: {c.RoundTrip(cxw, json)}");
            }

            n++;
        }

        Assert.True(n >= 30, $"only {n} value cases");
    }

    /// <summary>What <c>sample.cxi</c>'s reader must see for each skip case, as the generated C# writes it.</summary>
    private static byte[] Seen(string stem) => stem switch
    {
        "skip-new-field" => WireCodec.Encode(OptionalsCodec.Instance, new Optionals(null, null, "a", null, null, null, null, null)),
        "skip-unknown-enum-optional" => WireCodec.Encode(OptionalsCodec.Instance, new Optionals(null, null, null, null, null, null, null, null)),
        "skip-new-param" => WireCodec.Encode(CatalogFindRequestCodec.Instance, new CatalogFindRequest("a", null)),
        "skip-unknown-enum-item" => WireCodec.Encode(
            CollectionsCodec.Instance,
            new Collections(
                [], [], [], [], new Dictionary<string, long>(), new Dictionary<Guid, Money>(),
                new Dictionary<DateOnly, IReadOnlyList<string>>(), new Dictionary<bool, sbyte>(), [],
                new Dictionary<int, string?>(), [], [], [], [], [], [Kind.Stock, null, null])),
        _ => throw new InvalidOperationException($"{stem}: no skip case"),
    };

    [Fact]
    public void An_older_generated_reader_skips_what_a_newer_writer_added()
    {
        var n = 0;
        foreach (var stem in Repo.Stems("skip"))
        {
            var b = Path.Combine(Repo.GoldenDir, stem);
            var c = CaseOf(HeadOf(Repo.Text(b + ".skip")))!;
            var newer = File.ReadAllBytes(b + ".cxw");
            Assert.Null(c.RefuseCxw(newer));
            Assert.Equal(Convert.ToHexString(Seen(stem)), Convert.ToHexString(c.Rewrite(newer)));
            n++;
        }

        Assert.Equal(4, n);
    }

    [Fact]
    public async Task Every_bad_case_is_refused_with_its_code()
    {
        var seen = new HashSet<WireCode>();
        foreach (var stem in Repo.Stems("error"))
        {
            var b = Path.Combine(Repo.GoldenDir, stem);
            var head = Repo.Text(b + ".type");
            var want = WireCodes.Parse(Repo.Text(b + ".error")) ?? throw new InvalidOperationException(stem);
            var cxw = File.Exists(b + ".cxw") ? File.ReadAllBytes(b + ".cxw") : null;
            WireCode? got;
            if (ReplyMethod(head) is { } m)
            {
                if (cxw is null)
                {
                    // The generated code never reads a reply's JSON: the JSON debug mode's replies are for people.
                    continue;
                }

                var f = await Assert.ThrowsAsync<RpcException>(() => ReplyAsync(m, cxw));
                got = FailureCode(f);
            }
            else
            {
                var c = CaseOf(head)!;
                got = cxw is not null ? c.RefuseCxw(cxw) : c.RefuseJson(Repo.Text(b + ".json"));
            }

            Assert.True(got == want, $"{stem}: refused with {got}, not {want}");
            seen.Add(want);
        }

        foreach (var code in WireCodes.All)
        {
            Assert.True(seen.Contains(code), $"no bad case reached code `{code.Text()}` through the generated code");
        }
    }

    [Fact]
    public void Every_frames_case_splits_as_its_status_says()
    {
        foreach (var stem in Repo.Stems("frames"))
        {
            var b = Path.Combine(Repo.GoldenDir, stem);
            var status = Repo.Text(b + ".status").Split(' ');
            var d = new Deframer(WireCodec.DefaultMaxMessageBytes);
            d.Push(File.ReadAllBytes(b + ".frames"));
            var count = 0;
            RpcStatus got;
            try
            {
                while (d.Next() is not null)
                {
                    count++;
                }

                d.Finish();
                got = RpcStatus.Ok;
            }
            catch (RpcException e)
            {
                got = e.Status;
            }

            Assert.True(uint.Parse(status[0]) == (uint)got, $"{stem}: {got}");
            Assert.Equal(status[1], StatusText.Name(got));
            if (got == RpcStatus.Ok)
            {
                Assert.Equal(int.Parse(status[2]), count);
            }
        }
    }
}
