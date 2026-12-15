using System.Threading.Channels;
using Microsoft.Extensions.DependencyInjection;

namespace Crossdock.Rpc;

/// <summary>How a generated <c>&lt;Service&gt;Local</c> runs (ARCH 8, decisions 6, 20 and 21).</summary>
public sealed record RpcLocalOptions
{
    /// <summary>The minimum remaining budget; zero by default (decision 20).</summary>
    public TimeSpan MinBudget { get; init; } = TimeSpan.Zero;

    /// <summary>Strict mode: off by default, on in test hosts (decision 21).</summary>
    public bool StrictMode { get; init; }
}

/// <summary>
/// The implementation a <c>&lt;Service&gt;Local</c> calls, and the services a call runs in. <see cref="Of"/> calls one
/// object. <see cref="Scoped"/> is what <c>Add&lt;Service&gt;</c> uses (decisions 13 and 31): each call runs in a new
/// DI scope, with the implementation registered as a keyed service (<see cref="RpcLocal.ImplementationKey"/>) and the
/// call's actor and correlation ID set there, as a remote server's per-request scope would be; and the caller's own
/// actor and correlation ID are read from the caller's services.
/// </summary>
public abstract class RpcLocalTarget<TService>
    where TService : class
{
    private protected RpcLocalTarget()
    {
    }

    /// <summary>Every call goes to <paramref name="implementation"/>, with no DI scope.</summary>
    public static RpcLocalTarget<TService> Of(TService implementation) => new Fixed(implementation);

    /// <summary>Each call resolves the keyed implementation in a new scope made from <paramref name="caller"/>'s services.</summary>
    public static RpcLocalTarget<TService> Scoped(IServiceProvider caller) => new InScope(caller);

    /// <summary>The metadata a call sends, with the caller's actor and correlation ID filled in.</summary>
    internal abstract RpcMetadata Outgoing(RpcMetadata metadata);

    /// <summary>The implementation for one call, whose callee-side metadata is <paramref name="metadata"/>.</summary>
    internal abstract Lease Open(RpcMetadata metadata);

    internal readonly struct Lease(TService service, AsyncServiceScope? scope)
    {
        public TService Service { get; } = service;

        public ValueTask DisposeAsync() => scope is { } s ? s.DisposeAsync() : ValueTask.CompletedTask;
    }

    private sealed class Fixed(TService implementation) : RpcLocalTarget<TService>
    {
        internal override RpcMetadata Outgoing(RpcMetadata metadata) => metadata;

        internal override Lease Open(RpcMetadata metadata) => new(implementation, null);
    }

    private sealed class InScope(IServiceProvider caller) : RpcLocalTarget<TService>
    {
        private readonly IServiceScopeFactory _scopes = caller.GetRequiredService<IServiceScopeFactory>();
        private readonly IRpcActorLink? _link = caller.GetService<IRpcActorLink>();

        internal override RpcMetadata Outgoing(RpcMetadata metadata) => RpcActorLinks.Outgoing(metadata, _link, caller);

        internal override Lease Open(RpcMetadata metadata)
        {
            var scope = _scopes.CreateAsyncScope();
            try
            {
                var service = scope.ServiceProvider.GetRequiredKeyedService<TService>(RpcLocal.ImplementationKey);
                RpcActorLinks.Incoming(metadata, scope.ServiceProvider);
                return new Lease(service, scope);
            }
            catch
            {
                scope.Dispose();
                throw;
            }
        }
    }
}

/// <summary>
/// The in-process adapter's runtime (ARCH 8, decision 2; wiki ARCH-Contract-IDL-Format, "Location transparency"). A
/// generated <c>&lt;Service&gt;Local</c> calls the implementation directly, but runs what a remote call runs around it:
/// the cancellation and minimum budget checks, strict mode's call counter, the metadata a remote reader would see, the
/// command key, the deadline, and in strict mode a cxw round trip of the request and the reply. A port of Rust's
/// <c>arch_wire::local</c>.
/// </summary>
public static class RpcLocal
{
    /// <summary>The key under which a host registers a service's implementation for its in-process adapter.</summary>
    public const string ImplementationKey = "crossdock-rpc-local";

    /// <summary>
    /// A unary call through the in-process adapter: <paramref name="call"/> calls the implementation with the request
    /// and gives the reply the wire would carry.
    /// </summary>
    public static async Task<R> UnaryAsync<TService, Q, R>(
        RpcLocalTarget<TService> target, RpcLocalOptions options, CallStart start, IRecordCodec<Q> requestCodec, Q request,
        IRecordCodec<R> replyCodec, Func<TService, Q, CancellationToken, Task<R>> call, CancellationToken cancellationToken)
        where TService : class
    {
        var (scope, sent) = Enter(target, options, start, count: true, cancellationToken);
        if (options.StrictMode)
        {
            request = RoundTrip(requestCodec, request, RpcStatus.InvalidArgument, "the request");
        }

        var lease = target.Open(sent);
        R reply;
        try
        {
            using var cts = Linked(scope.Deadline, cancellationToken);
            Task<R> task;
            using (Callee(scope, sent, options))
            {
                task = call(lease.Service, request, cts.Token);
            }

            try
            {
                reply = await task.ConfigureAwait(false);
            }
            catch (OperationCanceledException) when (cts.IsCancellationRequested && !cancellationToken.IsCancellationRequested)
            {
                throw new RpcException(RpcStatus.DeadlineExceeded, "the deadline passed before the handler finished");
            }
        }
        finally
        {
            await lease.DisposeAsync().ConfigureAwait(false);
        }

        return options.StrictMode ? RoundTrip(replyCodec, reply, RpcStatus.Internal, "the reply") : reply;
    }

    /// <summary>
    /// The checks a remote client runs before it sends: cancellation (an <see cref="OperationCanceledException"/>, as
    /// the remote client throws), the minimum budget and, when <paramref name="count"/>, strict mode's count. Gives the
    /// scope in force and the metadata a remote server would read.
    /// </summary>
    internal static (RpcScope Scope, RpcMetadata Sent) Enter<TService>(
        RpcLocalTarget<TService> target, RpcLocalOptions options, CallStart start, bool count, CancellationToken cancellationToken)
        where TService : class
    {
        cancellationToken.ThrowIfCancellationRequested();
        var scope = RpcScope.Current;
        RpcBudget.Check(scope.Deadline, options.MinBudget);
        if (count)
        {
            scope.CountCall(start.Path, start.Batch);
        }

        return (scope, target.Outgoing(scope.Metadata).AsSent(start.IdempotencyKey));
    }

    /// <summary>The callee's scope: the caller's deadline, the sent metadata, and a fresh count in strict mode (decision 25).</summary>
    internal static IDisposable Callee(RpcScope caller, RpcMetadata sent, RpcLocalOptions options) =>
        RpcScope.Open(caller.Deadline, sent, options.StrictMode || caller.IsStrict ? new RpcCallCounter() : null);

    /// <summary>The handler's token: the caller's, and the deadline's.</summary>
    internal static CancellationTokenSource Linked(RpcDeadline? deadline, CancellationToken cancellationToken)
    {
        var cts = CancellationTokenSource.CreateLinkedTokenSource(cancellationToken);
        if (deadline is { } d)
        {
            cts.CancelAfter(d.Remaining);
        }

        return cts;
    }

    /// <summary>Strict mode's round trip: written as cxw and read back, failing with <paramref name="status"/>.</summary>
    private static T RoundTrip<T>(IRecordCodec<T> codec, T value, RpcStatus status, string what)
    {
        try
        {
            return WireCodec.Decode(codec, WireCodec.Encode(codec, value));
        }
        catch (WireException e)
        {
            throw new RpcException(status, $"{what}: {e.Message}");
        }
    }
}

/// <summary>
/// A channel to a service's dispatch in the same process, for a <c>&lt;Service&gt;Local</c>'s streaming methods: the
/// items are cxw messages on every path (wiki ARCH-Contract-IDL-Format, "Location transparency"). No bytes leave the
/// process. Each direction holds at most one unread message, so the handler's next item waits until the caller has
/// read the last one and an endless stream is read lazily. Each call runs the checks of a unary <c>Local</c> call
/// except the count, which the generated client's helpers make, and the handler runs in the callee's scope.
/// </summary>
public sealed class RpcLocalChannel<TService>(
    RpcLocalTarget<TService> target, IRpcDispatch<TService> dispatch, RpcLocalOptions options) : IRpcChannel
    where TService : class
{
    public ValueTask<IRpcCall> StartAsync(CallStart start, CancellationToken cancellationToken)
    {
        var index = -1;
        for (var i = 0; i < dispatch.Methods.Count; i++)
        {
            if (dispatch.Methods[i].Path == start.Path)
            {
                index = i;
                break;
            }
        }

        if (index < 0)
        {
            throw new RpcException(RpcStatus.Unimplemented, $"no method {start.Path}");
        }

        var (scope, sent) = RpcLocal.Enter(target, options, start, count: false, cancellationToken);
        var lease = target.Open(sent);
        var cts = RpcLocal.Linked(scope.Deadline, CancellationToken.None);
        var pair = new Pair(cts);
        Task task;
        using (RpcLocal.Callee(scope, sent, options))
        {
            task = Task.Run(() => dispatch.CallAsync(lease.Service, index, pair.Server, cts.Token), CancellationToken.None);
        }

        _ = pair.RunAsync(task, lease);
        return ValueTask.FromResult<IRpcCall>(pair.Client);
    }

    private sealed class Pair(CancellationTokenSource cts)
    {
        private readonly CancellationTokenSource _cts = cts;
        private readonly Channel<byte[]> _up = Channel.CreateBounded<byte[]>(1);
        private readonly Channel<byte[]> _down = Channel.CreateBounded<byte[]>(1);
        private RpcException? _failure;
        private volatile bool _disposed;

        public IRpcCall Client => new ClientEnd(this);

        public IRpcCall Server => new ServerEnd(this);

        public async Task RunAsync(Task handler, RpcLocalTarget<TService>.Lease lease)
        {
            try
            {
                await handler.ConfigureAwait(false);
            }
            catch (RpcException e)
            {
                _failure = e;
            }
            catch (OperationCanceledException) when (_cts.IsCancellationRequested)
            {
                _failure = _disposed
                    ? new RpcException(RpcStatus.Cancelled, "the call was cancelled")
                    : new RpcException(RpcStatus.DeadlineExceeded, "the deadline passed before the handler finished");
            }
            catch (Exception)
            {
                _failure = new RpcException(RpcStatus.Internal, "the handler threw an exception");
            }
            finally
            {
                _down.Writer.TryComplete();
                await lease.DisposeAsync().ConfigureAwait(false);
                _cts.Dispose();
            }
        }

        private sealed class ClientEnd(Pair p) : IRpcCall
        {
            public async ValueTask SendAsync(ReadOnlyMemory<byte> message, CancellationToken cancellationToken)
            {
                if (!await p._up.Writer.WaitToWriteAsync(cancellationToken).ConfigureAwait(false)
                    || !p._up.Writer.TryWrite(message.ToArray()))
                {
                    throw p._failure ?? new RpcException(RpcStatus.Cancelled, "the call has ended");
                }
            }

            public ValueTask CloseAsync(CancellationToken cancellationToken)
            {
                p._up.Writer.TryComplete();
                return ValueTask.CompletedTask;
            }

            public async ValueTask<byte[]?> ReceiveAsync(CancellationToken cancellationToken)
            {
                if (await p._down.Reader.WaitToReadAsync(cancellationToken).ConfigureAwait(false)
                    && p._down.Reader.TryRead(out var m))
                {
                    return m;
                }

                return p._failure is { } f ? throw f : null;
            }

            public ValueTask DisposeAsync()
            {
                p._disposed = true;
                p._up.Writer.TryComplete();
                try
                {
                    p._cts.Cancel();
                }
                catch (ObjectDisposedException)
                {
                    // The handler has already ended.
                }

                return ValueTask.CompletedTask;
            }
        }

        private sealed class ServerEnd(Pair p) : IRpcCall
        {
            public async ValueTask SendAsync(ReadOnlyMemory<byte> message, CancellationToken cancellationToken)
            {
                if (p._disposed)
                {
                    throw new RpcException(RpcStatus.Cancelled, "the call has ended");
                }

                await p._down.Writer.WriteAsync(message.ToArray(), cancellationToken).ConfigureAwait(false);
            }

            public ValueTask CloseAsync(CancellationToken cancellationToken) => ValueTask.CompletedTask;

            public async ValueTask<byte[]?> ReceiveAsync(CancellationToken cancellationToken)
            {
                if (await p._up.Reader.WaitToReadAsync(cancellationToken).ConfigureAwait(false)
                    && p._up.Reader.TryRead(out var m))
                {
                    return m;
                }

                return null;
            }

            public ValueTask DisposeAsync() => ValueTask.CompletedTask;
        }
    }
}
