using System.Text;
using Microsoft.AspNetCore.Builder;
using Microsoft.AspNetCore.Http;
using Microsoft.AspNetCore.Http.Features;
using Microsoft.AspNetCore.Routing;
using Microsoft.Extensions.DependencyInjection;
using Microsoft.Extensions.Logging;

namespace Crossdock.Rpc;

/// <summary>The server binding's limits.</summary>
public sealed record RpcServerOptions
{
    /// <summary>
    /// The largest message received or sent, and the largest JSON debug mode request body; a larger one is
    /// <c>RESOURCE_EXHAUSTED</c>. 4 MiB by default.
    /// </summary>
    public int MaxMessageBytes { get; init; } = WireCodec.DefaultMaxMessageBytes;

    /// <summary>
    /// Strict mode (ARCH 8, decisions 9 and 21): each handler runs in a scope with a fresh call counter, so a method
    /// that is not <c>@batch</c>, called twice by one handler, fails with <c>FAILED_PRECONDITION</c> before it is sent.
    /// Off by default; test hosts turn it on.
    /// </summary>
    public bool StrictMode { get; init; }
}

/// <summary>
/// The ASP.NET Core binding of the RPC protocol (decisions 50 and 52; wiki ARCH-RPC-Format, "Transport", "Deadlines
/// and cancellation" and "JSON debug mode"): one endpoint per method at <c>/&lt;package&gt;.&lt;Service&gt;/&lt;method&gt;</c>.
/// A port of Rust's <c>arch_rpc::RpcServer</c>, with the same refusals, statuses and messages.
/// </summary>
/// <remarks>
/// <para>
/// Binary mode (<c>application/grpc+cxw</c>) needs HTTP/2. The handler's first message, or its end, answers the
/// request's header section: a call that fails before any message is answered Trailers-Only; otherwise the messages
/// stream and the status follows in the trailers. The JSON debug mode (<c>application/json</c>) serves unary methods
/// on HTTP/1.1 and HTTP/2.
/// </para>
/// <para>
/// Each call resolves the service from the request's services (decision 52) and runs its handler in an
/// <see cref="RpcScope"/> made from the request's <c>grpc-timeout</c> and metadata (decision 49). The handler's
/// cancellation token fires when the client resets the stream or the deadline passes.
/// </para>
/// <para>
/// Only the service's own paths are mapped: a request for another path is not answered here, so ASP.NET Core's
/// 404 answers it, which a gRPC client reads as <c>UNIMPLEMENTED</c>.
/// </para>
/// </remarks>
public static class RpcEndpoints
{
    private const string GrpcCxw = "application/grpc+cxw";
    private const string Json = "application/json";

    /// <summary>Maps every method of <paramref name="dispatch"/>; the generated <c>Map&lt;Service&gt;</c> calls it.</summary>
    public static IEndpointConventionBuilder Map<TService>(
        IEndpointRouteBuilder endpoints, IRpcDispatch<TService> dispatch, RpcServerOptions? options = null)
        where TService : notnull
    {
        var o = options ?? new RpcServerOptions();
        var builders = new List<IEndpointConventionBuilder>();
        for (var i = 0; i < dispatch.Methods.Count; i++)
        {
            var index = i;
            var method = dispatch.Methods[i];
            builders.Add(endpoints.Map(method.Path, ctx => HandleAsync(ctx, dispatch, index, method, o)).WithDisplayName("RPC " + method.Path));
        }

        return new Composite(builders);
    }

    /// <summary>The media type of <c>content-type</c>, lowercased, without parameters.</summary>
    private static string MediaType(HttpRequest req) =>
        req.Headers.ContentType.ToString().Split(';')[0].Trim().ToLowerInvariant();

    private static async Task HandleAsync<TService>(
        HttpContext ctx, IRpcDispatch<TService> dispatch, int index, RpcMethod method, RpcServerOptions options)
        where TService : notnull
    {
        var req = ctx.Request;
        var ct = MediaType(req);
        var grpc = ct.StartsWith("application/grpc", StringComparison.Ordinal);
        if (!HttpMethods.IsPost(req.Method))
        {
            await RpcProblems.WriteAsync(ctx.Response, RpcProblems.Refused(405, $"RPC methods are called with POST, not {req.Method}")).ConfigureAwait(false);
            return;
        }

        if (grpc && ct != GrpcCxw)
        {
            await RpcProblems.WriteAsync(ctx.Response, RpcProblems.Refused(415, $"the content type {ct} is not served: use {GrpcCxw} or {Json}")).ConfigureAwait(false);
            return;
        }

        if (grpc && !HttpProtocol.IsHttp2(req.Protocol))
        {
            await RpcProblems.WriteAsync(ctx.Response, RpcProblems.Refused(505, $"{GrpcCxw} calls need HTTP/2; {req.Protocol} serves only the JSON debug mode")).ConfigureAwait(false);
            return;
        }

        if (grpc)
        {
            await BinaryAsync(ctx, dispatch, index, options).ConfigureAwait(false);
            return;
        }

        if (ct == Json)
        {
            await JsonAsync(ctx, dispatch, index, method, options).ConfigureAwait(false);
            return;
        }

        var shown = "\"" + ct.Replace("\\", "\\\\").Replace("\"", "\\\"") + "\"";
        await RpcProblems.WriteAsync(ctx.Response, RpcProblems.Refused(415, $"the content type {shown} is not served: use {GrpcCxw} or {Json}")).ConfigureAwait(false);
    }

    /// <summary>
    /// The call's deadline and metadata from its header fields. Throws <c>INVALID_ARGUMENT</c> for a
    /// <c>grpc-timeout</c> that is not valid.
    /// </summary>
    private static (RpcDeadline? Deadline, RpcMetadata Metadata) Context(HttpRequest req)
    {
        RpcDeadline? deadline = null;
        if (req.Headers.TryGetValue("grpc-timeout", out var tv))
        {
            var raw = tv.ToString();
            var t = Frame.ParseTimeout(raw)
                ?? throw new RpcException(RpcStatus.InvalidArgument, $"grpc-timeout \"{raw.Replace("\\", "\\\\").Replace("\"", "\\\"")}\" is not valid");
            deadline = RpcDeadline.After(t);
        }

        var metadata = RpcMetadata.Read(name => req.Headers.TryGetValue(name, out var v) ? v.ToString() : null);
        return (deadline, metadata);
    }

    /// <summary>
    /// Runs <paramref name="work"/> in the call's scope until it ends, the deadline passes or the client goes away.
    /// Returns null when the client went away. Any exception other than <see cref="RpcException"/> is <c>INTERNAL</c>.
    /// </summary>
    private static async Task<(T? Value, RpcException? Failure, bool Aborted)> GuardedAsync<T>(
        HttpContext ctx, RpcDeadline? deadline, RpcMetadata metadata, bool strict, Func<CancellationToken, Task<T>> work)
    {
        using var cts = CancellationTokenSource.CreateLinkedTokenSource(ctx.RequestAborted);
        if (deadline is { } d)
        {
            cts.CancelAfter(d.Remaining);
        }

        Task<T> task;
        using (RpcScope.Open(deadline, metadata, strict ? new RpcCallCounter() : null))
        {
            task = Task.Run(
                () =>
                {
                    RpcActorLinks.Incoming(metadata, ctx.RequestServices);
                    return work(cts.Token);
                },
                CancellationToken.None);
        }

        try
        {
            await task.WaitAsync(cts.Token).ConfigureAwait(false);
            return (await task.ConfigureAwait(false), null, false);
        }
        catch (Exception) when (ctx.RequestAborted.IsCancellationRequested)
        {
            Observe(task);
            return (default, null, true);
        }
        catch (OperationCanceledException) when (cts.IsCancellationRequested)
        {
            Observe(task);
            return (default, new RpcException(RpcStatus.DeadlineExceeded, "the deadline passed before the handler finished"), false);
        }
        catch (RpcException e)
        {
            return (default, e, false);
        }
        catch (Exception e)
        {
            ctx.RequestServices.GetService<ILoggerFactory>()?.CreateLogger(typeof(RpcEndpoints))
                .LogError(e, "The RPC handler of {Path} threw an exception", ctx.Request.Path);
            return (default, new RpcException(RpcStatus.Internal, "the handler threw an exception"), false);
        }
    }

    /// <summary>Lets a handler that is still running finish on its own, observing its exception.</summary>
    private static void Observe(Task task) =>
        _ = task.ContinueWith(t => _ = t.Exception, CancellationToken.None, TaskContinuationOptions.OnlyOnFaulted, TaskScheduler.Default);

    // -----------------------------------------------------------------------------------------------------------
    // The binary mode

    private static async Task BinaryAsync<TService>(HttpContext ctx, IRpcDispatch<TService> dispatch, int index, RpcServerOptions options)
        where TService : notnull
    {
        // The message limit bounds each message; a streaming call's body has no total limit.
        if (ctx.Features.Get<IHttpMaxRequestBodySizeFeature>() is { IsReadOnly: false } size)
        {
            size.MaxRequestBodySize = null;
        }

        RpcDeadline? deadline;
        RpcMetadata metadata;
        try
        {
            (deadline, metadata) = Context(ctx.Request);
        }
        catch (RpcException f)
        {
            await TrailersOnlyAsync(ctx.Response, f).ConfigureAwait(false);
            return;
        }

        var service = ctx.RequestServices.GetRequiredService<TService>();
        var call = new ServerCall(ctx, options.MaxMessageBytes);
        var (_, failure, aborted) = await GuardedAsync<bool>(ctx, deadline, metadata, options.StrictMode, async token =>
        {
            await dispatch.CallAsync(service, index, call, token).ConfigureAwait(false);
            return true;
        }).ConfigureAwait(false);
        if (!aborted)
        {
            await call.EndAsync(failure).ConfigureAwait(false);
        }
    }

    /// <summary>A Trailers-Only response: one header section with the status, and no content.</summary>
    private static async Task TrailersOnlyAsync(HttpResponse response, RpcException f)
    {
        response.StatusCode = 200;
        response.ContentType = GrpcCxw;
        response.Headers["grpc-status"] = ((uint)f.Status).ToString(System.Globalization.CultureInfo.InvariantCulture);
        response.Headers["grpc-message"] = StatusText.PercentEncode(f.Detail);
        if (f.PushbackMs is { } pushback)
        {
            response.Headers[RetryPushback.Field] = RetryPushback.Write(pushback);
        }

        await response.CompleteAsync().ConfigureAwait(false);
    }

    /// <summary>The server's end of a binary call.</summary>
    private sealed class ServerCall(HttpContext ctx, int max) : IRpcCall
    {
        private readonly Deframer _deframer = new(max);
        private readonly SemaphoreSlim _write = new(1, 1);
        private readonly byte[] _buffer = new byte[16 * 1024];
        private bool _ended;
        private bool _failed;
        private bool _started;
        private bool _done;

        public async ValueTask SendAsync(ReadOnlyMemory<byte> message, CancellationToken cancellationToken)
        {
            if (message.Length > max)
            {
                throw new RpcException(RpcStatus.ResourceExhausted, $"a reply of {message.Length} bytes is over the limit of {max}");
            }

            var framed = Frame.Message(message.Span);
            await _write.WaitAsync(cancellationToken).ConfigureAwait(false);
            try
            {
                if (_done)
                {
                    throw new RpcException(RpcStatus.Cancelled, "the call has ended");
                }

                var response = ctx.Response;
                if (!_started)
                {
                    _started = true;
                    response.StatusCode = 200;
                    response.ContentType = GrpcCxw;
                }

                await response.Body.WriteAsync(framed, cancellationToken).ConfigureAwait(false);
                await response.Body.FlushAsync(cancellationToken).ConfigureAwait(false);
            }
            finally
            {
                _write.Release();
            }
        }

        public ValueTask CloseAsync(CancellationToken cancellationToken) => ValueTask.CompletedTask;

        public async ValueTask<byte[]?> ReceiveAsync(CancellationToken cancellationToken)
        {
            if (_failed)
            {
                return null;
            }

            while (true)
            {
                byte[]? m;
                try
                {
                    m = _deframer.Next();
                }
                catch (RpcException)
                {
                    _failed = true;
                    throw;
                }

                if (m is not null)
                {
                    return m;
                }

                if (_ended)
                {
                    return null;
                }

                int n;
                try
                {
                    n = await ctx.Request.Body.ReadAsync(_buffer, cancellationToken).ConfigureAwait(false);
                }
                catch (Exception e) when (e is IOException or BadHttpRequestException && !cancellationToken.IsCancellationRequested)
                {
                    _failed = true;
                    throw new RpcException(RpcStatus.Cancelled, "the client ended the call");
                }

                if (n > 0)
                {
                    _deframer.Push(_buffer.AsSpan(0, n));
                    continue;
                }

                _ended = true;
                try
                {
                    _deframer.Finish();
                }
                catch (RpcException)
                {
                    _failed = true;
                    throw;
                }
            }
        }

        /// <summary>Ends the call with its status: Trailers-Only if no message was sent, otherwise in the trailers.</summary>
        public async Task EndAsync(RpcException? failure)
        {
            await _write.WaitAsync().ConfigureAwait(false);
            try
            {
                _done = true;
                var response = ctx.Response;
                if (!_started && failure is not null)
                {
                    await TrailersOnlyAsync(response, failure).ConfigureAwait(false);
                    return;
                }

                if (!_started)
                {
                    response.StatusCode = 200;
                    response.ContentType = GrpcCxw;
                    await response.StartAsync().ConfigureAwait(false);
                }

                response.AppendTrailer("grpc-status", failure is null ? "0" : ((uint)failure.Status).ToString(System.Globalization.CultureInfo.InvariantCulture));
                if (failure is not null)
                {
                    response.AppendTrailer("grpc-message", StatusText.PercentEncode(failure.Detail));
                    if (failure.PushbackMs is { } pushback)
                    {
                        response.AppendTrailer(RetryPushback.Field, RetryPushback.Write(pushback));
                    }
                }

                await response.CompleteAsync().ConfigureAwait(false);
            }
            finally
            {
                _write.Release();
            }
        }

        public ValueTask DisposeAsync() => ValueTask.CompletedTask;
    }

    // -----------------------------------------------------------------------------------------------------------
    // The JSON debug mode

    private static async Task JsonAsync<TService>(
        HttpContext ctx, IRpcDispatch<TService> dispatch, int index, RpcMethod method, RpcServerOptions options)
        where TService : notnull
    {
        if (method.Kind != RpcMethodKind.Unary)
        {
            await RpcProblems.WriteAsync(ctx.Response, RpcProblems.Refused(415, $"{method.Path} is a streaming method; the JSON debug mode serves unary methods only")).ConfigureAwait(false);
            return;
        }

        RpcDeadline? deadline;
        RpcMetadata metadata;
        byte[] body;
        try
        {
            (deadline, metadata) = Context(ctx.Request);
            body = await ReadBodyAsync(ctx, options.MaxMessageBytes).ConfigureAwait(false);
        }
        catch (RpcException f)
        {
            await RpcProblems.WriteAsync(ctx.Response, RpcProblems.Failed(f)).ConfigureAwait(false);
            return;
        }

        var service = ctx.RequestServices.GetRequiredService<TService>();
        var (outcome, failure, aborted) = await GuardedAsync(ctx, deadline, metadata, options.StrictMode, token => dispatch.CallJsonAsync(service, index, body, token)).ConfigureAwait(false);
        if (aborted)
        {
            return;
        }

        if (failure is not null || outcome!.Failed is not null)
        {
            await RpcProblems.WriteAsync(ctx.Response, RpcProblems.Failed(failure ?? outcome!.Failed!)).ConfigureAwait(false);
        }
        else if (outcome.ContractError is { } e)
        {
            await RpcProblems.WriteAsync(ctx.Response, RpcProblems.Contract(e)).ConfigureAwait(false);
        }
        else
        {
            ctx.Response.StatusCode = 200;
            ctx.Response.ContentType = Json;
            await ctx.Response.Body.WriteAsync(Encoding.UTF8.GetBytes(outcome.Value!.ToText())).ConfigureAwait(false);
        }
    }

    /// <summary>Reads the request body, up to <paramref name="limit"/> bytes.</summary>
    private static async Task<byte[]> ReadBodyAsync(HttpContext ctx, int limit)
    {
        using var buffer = new MemoryStream();
        var chunk = new byte[16 * 1024];
        try
        {
            int n;
            while ((n = await ctx.Request.Body.ReadAsync(chunk, ctx.RequestAborted).ConfigureAwait(false)) > 0)
            {
                if (buffer.Length + n > limit)
                {
                    throw new RpcException(RpcStatus.ResourceExhausted, $"the request is over {limit} bytes");
                }

                buffer.Write(chunk, 0, n);
            }
        }
        catch (Exception e) when (e is IOException or BadHttpRequestException or OperationCanceledException)
        {
            throw new RpcException(RpcStatus.Cancelled, "the client ended the call");
        }

        return buffer.ToArray();
    }

    private sealed class Composite(List<IEndpointConventionBuilder> builders) : IEndpointConventionBuilder
    {
        public void Add(Action<EndpointBuilder> convention)
        {
            foreach (var b in builders)
            {
                b.Add(convention);
            }
        }

        public void Finally(Action<EndpointBuilder> finallyConvention)
        {
            foreach (var b in builders)
            {
                b.Finally(finallyConvention);
            }
        }
    }
}
