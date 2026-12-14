using System.Runtime.CompilerServices;

namespace Crossdock.Rpc;

// Calls (wiki ARCH-RPC-Format; decisions 33 to 38 and 49 to 52): the transport abstractions (IRpcChannel, IRpcCall),
// a service's dispatch (IRpcDispatch), and the helpers generated clients and dispatch call, so the rules of the
// protocol live here once. A port of Rust's `arch_wire::call`, with the same messages.
//
// C# differs from Rust in three ways. A transport status is an RpcException (decision 51), never a value. A
// server-streaming method with `! E` decides its contract error before its stream (`Task<Result<IAsyncEnumerable<T>,
// E>>`), so a contract error after items cannot happen; the success head is sent before the first item, which gives
// the same bytes as Rust's lazy head. And the deadline and metadata come from the ambient RpcScope (decision 49).

/// <summary>What a client asks a channel to open.</summary>
/// <param name="Path"><c>/&lt;package&gt;.&lt;Service&gt;/&lt;method&gt;</c>.</param>
/// <param name="IdempotencyKey">For an <c>@command</c> method, its parameter 1, sent as <c>idempotency-key</c>.</param>
/// <param name="Batch">
/// Whether the method is <c>@batch</c> (IDL format 3): strict mode's chatty-call counter allows it more than once.
/// </param>
public readonly record struct CallStart(string Path, Guid? IdempotencyKey = null, bool Batch = false);

/// <summary>One open call, at either end. Messages are cxw records; the transport frames them.</summary>
public interface IRpcCall : IAsyncDisposable
{
    /// <summary>Sends one message, waiting for flow control.</summary>
    ValueTask SendAsync(ReadOnlyMemory<byte> message, CancellationToken cancellationToken);

    /// <summary>Ends this side's messages.</summary>
    ValueTask CloseAsync(CancellationToken cancellationToken);

    /// <summary>
    /// The peer's next message, or null at the end of its messages. Throws <see cref="RpcException"/> with the status
    /// the call ended with.
    /// </summary>
    ValueTask<byte[]?> ReceiveAsync(CancellationToken cancellationToken);
}

/// <summary>The client side of a transport. The call's deadline and metadata come from <see cref="RpcScope.Current"/>.</summary>
public interface IRpcChannel
{
    ValueTask<IRpcCall> StartAsync(CallStart start, CancellationToken cancellationToken);
}

/// <summary>The form of a method.</summary>
public enum RpcMethodKind
{
    Unary,
    ServerStreaming,
    ClientStreaming,
}

/// <summary>A method as the server binding routes it.</summary>
/// <param name="Path"><c>/&lt;package&gt;.&lt;Service&gt;/&lt;method&gt;</c>.</param>
public sealed record RpcMethod(string Name, string Path, RpcMethodKind Kind, bool Command);

/// <summary>What a JSON debug mode call gives: the result's JSON, a contract error's JSON, or a status.</summary>
public sealed class JsonOutcome
{
    private JsonOutcome(JsonValue? value, JsonValue? contractError, RpcException? failed)
    {
        Value = value;
        ContractError = contractError;
        Failed = failed;
    }

    public JsonValue? Value { get; }

    public JsonValue? ContractError { get; }

    public RpcException? Failed { get; }

    public static JsonOutcome Of(JsonValue value) => new(value, null, null);

    public static JsonOutcome OfError(JsonValue error) => new(null, error, null);

    public static JsonOutcome OfFailure(RpcException failure) => new(null, null, failure);
}

/// <summary>A service's dispatch: what the server binding routes calls to. Generated as <c>&lt;Service&gt;Dispatch</c>.</summary>
public interface IRpcDispatch<in TService>
{
    IReadOnlyList<RpcMethod> Methods { get; }

    /// <summary>
    /// Runs method <paramref name="method"/> (an index into <see cref="Methods"/>) on an open call. An
    /// <see cref="RpcException"/> is the status to end the call with; returning ends it with status 0.
    /// </summary>
    Task CallAsync(TService service, int method, IRpcCall call, CancellationToken cancellationToken);

    /// <summary>Runs a unary method in the JSON debug mode, on the request body.</summary>
    Task<JsonOutcome> CallJsonAsync(TService service, int method, ReadOnlyMemory<byte> body, CancellationToken cancellationToken);
}

/// <summary>The helpers generated clients and dispatch call.</summary>
public static class RpcCalls
{
    // -----------------------------------------------------------------------------------------------------------
    // Client helpers

    private static byte[] RequestBytes<Q>(IRecordCodec<Q> codec, Q request)
    {
        try
        {
            return WireCodec.Encode(codec, request);
        }
        catch (WireException e)
        {
            throw new RpcException(RpcStatus.InvalidArgument, $"the request: {e.Message}");
        }
    }

    /// <summary>Reads exactly one reply message, then the end; a reply this client can't decode is <c>INTERNAL</c>.</summary>
    private static async Task<R> ReadReplyAsync<R>(IRpcCall call, IRecordCodec<R> codec, CancellationToken ct)
    {
        var m = await call.ReceiveAsync(ct).ConfigureAwait(false)
            ?? throw new RpcException(RpcStatus.Internal, "the call ended with no reply");
        R v;
        try
        {
            v = WireCodec.Decode(codec, m);
        }
        catch (WireException e)
        {
            throw new RpcException(RpcStatus.Internal, $"the reply: {e.Message}");
        }

        if (await call.ReceiveAsync(ct).ConfigureAwait(false) is not null)
        {
            throw new RpcException(RpcStatus.Internal, "more than one reply message");
        }

        return v;
    }

    /// <summary>Opens a call and sends its one request message.</summary>
    private static async Task<IRpcCall> OpenAsync<Q>(
        IRpcChannel channel, CallStart start, IRecordCodec<Q> codec, Q request, CancellationToken ct)
    {
        RpcScope.Current.CountCall(start.Path, start.Batch);
        var bytes = RequestBytes(codec, request);
        var call = await channel.StartAsync(start, ct).ConfigureAwait(false);
        try
        {
            await call.SendAsync(bytes, ct).ConfigureAwait(false);
            await call.CloseAsync(ct).ConfigureAwait(false);
            return call;
        }
        catch
        {
            await call.DisposeAsync().ConfigureAwait(false);
            throw;
        }
    }

    /// <summary>A unary call.</summary>
    public static async Task<R> UnaryAsync<Q, R>(
        IRpcChannel channel, CallStart start, IRecordCodec<Q> requestCodec, Q request, IRecordCodec<R> replyCodec,
        CancellationToken cancellationToken)
    {
        var call = await OpenAsync(channel, start, requestCodec, request, cancellationToken).ConfigureAwait(false);
        await using (call.ConfigureAwait(false))
        {
            return await ReadReplyAsync(call, replyCodec, cancellationToken).ConfigureAwait(false);
        }
    }

    /// <summary>
    /// A server-streaming call of a method without <c>! E</c>. The call starts when the stream is first enumerated
    /// and ends when the enumeration ends or is disposed.
    /// </summary>
    public static async IAsyncEnumerable<T> ServerStreamingAsync<Q, T>(
        IRpcChannel channel, CallStart start, IRecordCodec<Q> requestCodec, Q request, IRecordCodec<T> itemCodec,
        [EnumeratorCancellation] CancellationToken cancellationToken)
    {
        var call = await OpenAsync(channel, start, requestCodec, request, cancellationToken).ConfigureAwait(false);
        await using (call.ConfigureAwait(false))
        {
            await foreach (var item in Items(call, itemCodec, RpcStatus.Internal, cancellationToken).ConfigureAwait(false))
            {
                yield return item;
            }
        }
    }

    /// <summary>
    /// A server-streaming call of a method with <c>! E</c>: reads the head first (decision 36). On success the items
    /// follow in the returned stream, which ends the call when its enumeration ends or is disposed; a caller that
    /// never enumerates it should dispose its enumerator, or the call stays open until its deadline.
    /// </summary>
    public static async Task<Reply<IAsyncEnumerable<T>, E>> ServerStreamingCheckedAsync<Q, T, E>(
        IRpcChannel channel, CallStart start, IRecordCodec<Q> requestCodec, Q request, StreamHead<E> headCodec,
        IRecordCodec<T> itemCodec, CancellationToken cancellationToken)
    {
        var call = await OpenAsync(channel, start, requestCodec, request, cancellationToken).ConfigureAwait(false);
        var handedOver = false;
        try
        {
            var head = await call.ReceiveAsync(cancellationToken).ConfigureAwait(false)
                ?? throw new RpcException(RpcStatus.Internal, "the stream ended with no head");
            Reply<Unit, E> h;
            try
            {
                h = WireCodec.Decode(headCodec, head);
            }
            catch (WireException e)
            {
                throw new RpcException(RpcStatus.Internal, $"the stream head: {e.Message}");
            }

            if (h.IsError)
            {
                if (await call.ReceiveAsync(cancellationToken).ConfigureAwait(false) is not null)
                {
                    throw new RpcException(RpcStatus.Internal, "items after an error head");
                }

                return Reply<IAsyncEnumerable<T>, E>.Fail(h.Error);
            }

            handedOver = true;
            return Reply<IAsyncEnumerable<T>, E>.Ok(Owned(call, Items(call, itemCodec, RpcStatus.Internal, cancellationToken)));
        }
        finally
        {
            if (!handedOver)
            {
                await call.DisposeAsync().ConfigureAwait(false);
            }
        }
    }

    /// <summary>A client-streaming call: sends every item of <paramref name="items"/>, then reads the reply.</summary>
    public static async Task<R> ClientStreamingAsync<T, R>(
        IRpcChannel channel, CallStart start, IAsyncEnumerable<T> items, IRecordCodec<T> itemCodec,
        IRecordCodec<R> replyCodec, CancellationToken cancellationToken)
    {
        RpcScope.Current.CountCall(start.Path, start.Batch);
        var call = await channel.StartAsync(start, cancellationToken).ConfigureAwait(false);
        await using (call.ConfigureAwait(false))
        {
            await SendItemsAsync(call, items, itemCodec, RpcStatus.InvalidArgument, cancellationToken).ConfigureAwait(false);
            await call.CloseAsync(cancellationToken).ConfigureAwait(false);
            return await ReadReplyAsync(call, replyCodec, cancellationToken).ConfigureAwait(false);
        }
    }

    // -----------------------------------------------------------------------------------------------------------
    // Server helpers

    /// <summary>Reads exactly one request message (<c>INTERNAL</c> for none or two) and decodes it (<c>INVALID_ARGUMENT</c>).</summary>
    public static async Task<Q> ReadRequestAsync<Q>(IRpcCall call, IRecordCodec<Q> codec, CancellationToken cancellationToken)
    {
        var m = await call.ReceiveAsync(cancellationToken).ConfigureAwait(false)
            ?? throw new RpcException(RpcStatus.Internal, "a request with no message");
        if (await call.ReceiveAsync(cancellationToken).ConfigureAwait(false) is not null)
        {
            throw new RpcException(RpcStatus.Internal, "a request with more than one message");
        }

        try
        {
            return WireCodec.Decode(codec, m);
        }
        catch (WireException e)
        {
            throw new RpcException(RpcStatus.InvalidArgument, $"the request: {e.Message}");
        }
    }

    /// <summary>
    /// Checks a command's <c>idempotency-key</c> header, from the handler's <see cref="RpcScope"/>, against its
    /// parameter 1 (wiki ARCH-RPC-Format, "Commands").
    /// </summary>
    public static void CheckCommandKey(Guid key)
    {
        var header = RpcScope.Current.Metadata.IdempotencyKey;
        if (header is not { } k)
        {
            throw new RpcException(RpcStatus.InvalidArgument, "a command without an idempotency-key header");
        }

        if (k != key)
        {
            throw new RpcException(RpcStatus.InvalidArgument, "the idempotency-key header differs from parameter 1");
        }
    }

    /// <summary>Sends the reply record; a reply the codec refuses to write is <c>INTERNAL</c>.</summary>
    public static async Task SendReplyAsync<R>(IRpcCall call, IRecordCodec<R> codec, R reply, CancellationToken cancellationToken)
    {
        byte[] bytes;
        try
        {
            bytes = WireCodec.Encode(codec, reply);
        }
        catch (WireException e)
        {
            throw new RpcException(RpcStatus.Internal, $"the reply: {e.Message}");
        }

        await call.SendAsync(bytes, cancellationToken).ConfigureAwait(false);
        await call.CloseAsync(cancellationToken).ConfigureAwait(false);
    }

    /// <summary>Sends a server-streaming handler's items, then ends the call (a method without <c>! E</c>).</summary>
    public static async Task SendStreamAsync<T>(
        IRpcCall call, IAsyncEnumerable<T> items, IRecordCodec<T> codec, CancellationToken cancellationToken)
    {
        await SendItemsAsync(call, items, codec, RpcStatus.Internal, cancellationToken).ConfigureAwait(false);
        await call.CloseAsync(cancellationToken).ConfigureAwait(false);
    }

    /// <summary>
    /// Ends a server-streaming call of a method with <c>! E</c> (decision 36): the error head as the only message, or
    /// the success head (the empty record) and then the items.
    /// </summary>
    public static async Task SendStreamCheckedAsync<T, E>(
        IRpcCall call, Reply<IAsyncEnumerable<T>, E> result, StreamHead<E> headCodec, IRecordCodec<T> codec,
        CancellationToken cancellationToken)
    {
        if (result.IsError)
        {
            byte[] bytes;
            try
            {
                bytes = WireCodec.Encode(headCodec, Reply<Unit, E>.Fail(result.Error));
            }
            catch (WireException e)
            {
                throw new RpcException(RpcStatus.Internal, $"the error head: {e.Message}");
            }

            await call.SendAsync(bytes, cancellationToken).ConfigureAwait(false);
            await call.CloseAsync(cancellationToken).ConfigureAwait(false);
            return;
        }

        await call.SendAsync(ReadOnlyMemory<byte>.Empty, cancellationToken).ConfigureAwait(false);
        await SendStreamAsync(call, result.Value, codec, cancellationToken).ConfigureAwait(false);
    }

    /// <summary>The items a client-streaming handler reads; an item it can't decode is <c>INVALID_ARGUMENT</c>.</summary>
    public static IAsyncEnumerable<T> ServerItems<T>(IRpcCall call, IRecordCodec<T> codec, CancellationToken cancellationToken) =>
        Items(call, codec, RpcStatus.InvalidArgument, cancellationToken);

    /// <summary>The JSON debug mode's request: <c>INVALID_ARGUMENT</c> when it doesn't decode.</summary>
    public static Q JsonRequest<Q>(IRecordCodec<Q> codec, ReadOnlyMemory<byte> body)
    {
        try
        {
            return WireCodec.DecodeJson(codec, body.Span);
        }
        catch (WireException e)
        {
            throw new RpcException(RpcStatus.InvalidArgument, $"the request: {e.Message}");
        }
    }

    /// <summary>The outcome of a method without <c>! E</c>: the reply codec's JSON of the result.</summary>
    public static JsonOutcome JsonValueOutcome<R>(IRecordCodec<R> codec, R reply)
    {
        try
        {
            return JsonOutcome.Of(codec.ToJson(reply));
        }
        catch (WireException e)
        {
            return JsonOutcome.OfFailure(new RpcException(RpcStatus.Internal, $"the reply: {e.Message}"));
        }
    }

    /// <summary>The outcome of a method with <c>! E</c>: the result's JSON, or the error's JSON for the problem details.</summary>
    public static JsonOutcome JsonCheckedOutcome<T, E>(ResultReply<T, E> codec, Reply<T, E> reply)
    {
        try
        {
            return reply.IsError ? JsonOutcome.OfError(codec.ErrorJson(reply.Error)) : JsonOutcome.Of(codec.ToJson(reply));
        }
        catch (WireException e)
        {
            return JsonOutcome.OfFailure(new RpcException(RpcStatus.Internal, $"the reply: {e.Message}"));
        }
    }

    /// <summary>The <see cref="RpcException"/> of an unknown method index.</summary>
    public static RpcException NoSuchMethod(bool unary) =>
        new(RpcStatus.Unimplemented, unary ? "no such unary method" : "no such method");

    // -----------------------------------------------------------------------------------------------------------
    // Items

    /// <summary>Reads items; <paramref name="refused"/> is the status of an item this end can't read.</summary>
    private static async IAsyncEnumerable<T> Items<T>(
        IRpcCall call, IRecordCodec<T> codec, RpcStatus refused, [EnumeratorCancellation] CancellationToken ct)
    {
        while (await call.ReceiveAsync(ct).ConfigureAwait(false) is { } m)
        {
            T item;
            try
            {
                item = WireCodec.Decode(codec, m);
            }
            catch (WireException e)
            {
                throw new RpcException(refused, $"an item: {e.Message}");
            }

            yield return item;
        }
    }

    /// <summary>Sends items; <paramref name="refused"/> is the status of an item this end can't write.</summary>
    private static async Task SendItemsAsync<T>(
        IRpcCall call, IAsyncEnumerable<T> items, IRecordCodec<T> codec, RpcStatus refused, CancellationToken ct)
    {
        await foreach (var item in items.WithCancellation(ct).ConfigureAwait(false))
        {
            byte[] bytes;
            try
            {
                bytes = WireCodec.Encode(codec, item);
            }
            catch (WireException e)
            {
                throw new RpcException(refused, $"an item: {e.Message}");
            }

            await call.SendAsync(bytes, ct).ConfigureAwait(false);
        }
    }

    /// <summary>Enumerates <paramref name="items"/>, then disposes <paramref name="call"/>.</summary>
    private static async IAsyncEnumerable<T> Owned<T>(IRpcCall call, IAsyncEnumerable<T> items)
    {
        await using (call.ConfigureAwait(false))
        {
            await foreach (var item in items.ConfigureAwait(false))
            {
                yield return item;
            }
        }
    }
}
