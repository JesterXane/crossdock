using System.Collections.Concurrent;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading.Channels;
using static Crossdock.Rpc.Native.ArchRpcNative;

namespace Crossdock.Rpc.Native;

/// <summary>How a <see cref="NativeRpcChannel"/> calls.</summary>
public sealed record NativeRpcChannelOptions
{
    /// <summary>
    /// The minimum remaining budget (ARCH 8 decisions 6 and 20), as <see cref="RpcChannelOptions.MinBudget"/>: a call
    /// with less time left fails with <c>DEADLINE_EXCEEDED</c> before it crosses the ABI. Zero by default.
    /// </summary>
    public TimeSpan MinBudget { get; init; } = TimeSpan.Zero;
}

/// <summary>
/// The native transport (ARCH 8, wiki ARCH-RPC-FFI-Format): a Rust service loaded into this process from a library
/// built with <c>arch_rpc_ffi::export!</c>, called through <c>rpc-ffi/1</c>. The generated clients use it as they use
/// <see cref="RpcChannel"/>: the same paths, cxw messages, metadata, deadlines and statuses.
/// </summary>
/// <remarks>
/// <para>
/// The channel loads the library with <see cref="NativeLibrary.Load(string)"/> and reads its exports into its own
/// <see cref="ArchRpcLibrary"/> (decision 33), so several service libraries load side by side. It opens one host,
/// whose runtime thread runs the service, and one pump thread that waits on the host's completion queue and hands
/// each completion to its call.
/// </para>
/// <para>
/// Disposing the channel releases every call still open, which cancels it, and closes the host. The library itself
/// stays loaded for the rest of the process, as libraries .NET loads for <c>DllImport</c> do.
/// </para>
/// </remarks>
public sealed class NativeRpcChannel : IRpcChannel, IDisposable
{
    private const uint PollBatch = 64;

    /// <summary>How long the pump waits for a completion before it checks whether the channel is disposed.</summary>
    private const uint PumpWaitMs = 200;

    private readonly ArchRpcLibrary _lib;
    /// <summary>The host handle, an <c>archrpc_host*</c>.</summary>
    private readonly nint _host;
    private readonly NativeRpcChannelOptions _options;
    private readonly Thread _pump;
    private readonly object _disposeGate = new();

    /// <summary>Calls whose end completion has not arrived, by tag.</summary>
    private readonly ConcurrentDictionary<ulong, NativeCall> _running = new();

    /// <summary>Calls whose handle is not released, by tag.</summary>
    private readonly ConcurrentDictionary<ulong, NativeCall> _unreleased = new();

    private long _nextTag;
    private volatile bool _disposed;

    /// <summary>Loads <paramref name="libraryPath"/> and opens a host on it.</summary>
    /// <exception cref="InvalidOperationException">
    /// The library is for another major version of the ABI, or <c>archrpc_open</c> failed; the message says why.
    /// </exception>
    public unsafe NativeRpcChannel(string libraryPath, NativeRpcChannelOptions? options = null)
    {
        ArgumentException.ThrowIfNullOrWhiteSpace(libraryPath);
        LibraryPath = libraryPath;
        _options = options ?? new NativeRpcChannelOptions();
        _lib = new ArchRpcLibrary(NativeLibrary.Load(libraryPath));
        var version = _lib.archrpc_abi_version();
        if (version >> 16 != ARCHRPC_ABI_MAJOR)
        {
            throw new InvalidOperationException(
                $"{libraryPath} is RPC FFI {version >> 16}.{version & 0xFFFF}; this client is built for {ARCHRPC_ABI_MAJOR}.{ARCHRPC_ABI_MINOR}");
        }

        var o = new archrpc_open_options
        {
            size = (uint)sizeof(archrpc_open_options),
            abi_major = ARCHRPC_ABI_MAJOR,
            abi_minor = ARCHRPC_ABI_MINOR,
        };
        archrpc_host* host;
        var s = _lib.archrpc_open(&o, &host);
        if (s != ARCHRPC_OK)
        {
            throw new InvalidOperationException($"{libraryPath}: archrpc_open returned {s}: {ErrorMessage(null)}");
        }

        _host = (nint)host;
        Methods = ReadMethods();
        _pump = new Thread(Pump) { IsBackground = true, Name = "archrpc-pump" };
        _pump.Start();
    }

    /// <summary>The library this channel loaded.</summary>
    public string LibraryPath { get; }

    /// <summary>The service's methods, as <c>archrpc_methods</c> lists them.</summary>
    public IReadOnlyList<RpcMethod> Methods { get; }

    /// <summary>Whether the library serves a method of <paramref name="service"/> (<c>&lt;package&gt;.&lt;Service&gt;</c>).</summary>
    public bool Serves(string service) => Methods.Any(m => m.Path.StartsWith($"/{service}/", StringComparison.Ordinal));

    public unsafe ValueTask<IRpcCall> StartAsync(CallStart start, CancellationToken cancellationToken)
    {
        ObjectDisposedException.ThrowIf(_disposed, this);
        cancellationToken.ThrowIfCancellationRequested();
        var scope = RpcScope.Current;
        var left = RpcBudget.Check(scope.Deadline, _options.MinBudget);
        var m = scope.Metadata;
        var tag = (ulong)Interlocked.Increment(ref _nextTag);
        var o = new archrpc_call_options
        {
            size = (uint)sizeof(archrpc_call_options),
            tag = tag,
            priority_urgency = m.Priority.Urgency,
            priority_incremental = (byte)(m.Priority.Incremental ? 1 : 0),
        };
        if (left is { } l)
        {
            o.flags |= ARCHRPC_HAS_DEADLINE;
            o.deadline_ns = l.Ticks >= long.MaxValue / 100 ? ulong.MaxValue : (ulong)l.Ticks * 100;
        }

        if (start.IdempotencyKey is { } key)
        {
            o.flags |= ARCHRPC_HAS_IDEMPOTENCY_KEY;
            var bytes = WireText.UuidBytes(key);
            for (var i = 0; i < 16; i++)
            {
                o.idempotency_key[i] = bytes[i];
            }
        }

        var path = Encoding.UTF8.GetBytes(start.Path);
        var traceparent = Utf8(m.TraceParent?.Text);
        var baggage = Utf8(m.Baggage);
        var actor = Utf8(m.Actor);
        var correlation = Utf8(m.CorrelationId);
        var tenant = Utf8(m.Tenant);
        var cell = Utf8(m.Cell);
        var identity = m.Identity;

        var call = new NativeCall(this, tag, cancellationToken);
        _running[tag] = call;
        _unreleased[tag] = call;
        int s;
        archrpc_call* handle;
        fixed (byte* pPath = path, pTrace = traceparent, pIdentity = identity, pBaggage = baggage)
        fixed (byte* pActor = actor, pCorrelation = correlation, pTenant = tenant, pCell = cell)
        {
            o.traceparent = pTrace;
            o.traceparent_len = Len(traceparent);
            o.identity = pIdentity;
            o.identity_len = Len(identity);
            o.baggage = pBaggage;
            o.baggage_len = Len(baggage);
            o.actor = pActor;
            o.actor_len = Len(actor);
            o.correlation_id = pCorrelation;
            o.correlation_id_len = Len(correlation);
            o.tenant = pTenant;
            o.tenant_len = Len(tenant);
            o.cell = pCell;
            o.cell_len = Len(cell);
            s = _lib.archrpc_call_start((archrpc_host*)_host, pPath, (ulong)path.Length, &o, &handle);
        }

        if (s != ARCHRPC_OK)
        {
            _running.TryRemove(tag, out _);
            _unreleased.TryRemove(tag, out _);
            call.Forget();
            throw Failed("archrpc_call_start", s);
        }

        call.Attach((nint)handle);
        return ValueTask.FromResult<IRpcCall>(call);
    }

    public unsafe void Dispose()
    {
        lock (_disposeGate)
        {
            if (_disposed)
            {
                return;
            }

            _disposed = true;
        }

        _pump.Join();
        foreach (var call in _unreleased.Values)
        {
            call.Release();
        }

        foreach (var call in _running.Values)
        {
            call.End(new RpcException(RpcStatus.Unavailable, "the native channel was disposed"));
        }

        _running.Clear();
        _ = _lib.archrpc_close((archrpc_host*)_host);
    }

    private static byte[]? Utf8(string? s) => s is null ? null : Encoding.UTF8.GetBytes(s);

    private static ulong Len(byte[]? b) => (ulong)(b?.Length ?? 0);

    private static unsafe string Text(byte* p, ulong len) => len == 0 ? "" : Encoding.UTF8.GetString(p, checked((int)len));

    /// <summary>The calling thread's error record on the host, or its last open failure when <paramref name="host"/> is null.</summary>
    private unsafe string ErrorMessage(archrpc_host* host)
    {
        var info = new archrpc_error_info { size = (uint)sizeof(archrpc_error_info) };
        return _lib.archrpc_host_error(host, &info) == ARCHRPC_OK ? Text(info.message, info.message_len) : "";
    }

    private unsafe string HostError() => ErrorMessage((archrpc_host*)_host);

    /// <summary>An export's failure as the status a client sees, with the host's message.</summary>
    private RpcException Failed(string export, int status)
    {
        var message = $"{export} returned {status}: {HostError()}";
        return status switch
        {
            ARCHRPC_QUEUE_FULL => new RpcException(RpcStatus.ResourceExhausted, message),
            ARCHRPC_POISONED or ARCHRPC_PANIC => new RpcException(RpcStatus.Unavailable, message),
            ARCHRPC_INVALID_ARGUMENT => new RpcException(RpcStatus.InvalidArgument, message),
            _ => new RpcException(RpcStatus.Internal, message),
        };
    }

    private unsafe RpcMethod[] ReadMethods()
    {
        uint count;
        var s = _lib.archrpc_methods((archrpc_host*)_host, null, 0, &count);
        if (s != ARCHRPC_OK)
        {
            throw new InvalidOperationException($"{LibraryPath}: archrpc_methods returned {s}: {HostError()}");
        }

        var infos = new archrpc_method_info[count];
        fixed (archrpc_method_info* p = infos)
        {
            s = _lib.archrpc_methods((archrpc_host*)_host, p, count, &count);
        }

        if (s != ARCHRPC_OK)
        {
            throw new InvalidOperationException($"{LibraryPath}: archrpc_methods returned {s}: {HostError()}");
        }

        return infos.Take((int)Math.Min(count, (uint)infos.Length)).Select(i =>
        {
            var path = Text(i.path, i.path_len);
            var kind = i.kind switch
            {
                ARCHRPC_SERVER_STREAMING => RpcMethodKind.ServerStreaming,
                ARCHRPC_CLIENT_STREAMING => RpcMethodKind.ClientStreaming,
                _ => RpcMethodKind.Unary,
            };
            return new RpcMethod(path[(path.LastIndexOf('/') + 1)..], path, kind, i.command == 1);
        }).ToArray();
    }

    /// <summary>The pump: waits on the completion queue and hands each completion to its call, until disposed.</summary>
    private unsafe void Pump()
    {
        var batch = new archrpc_completion[PollBatch];
        while (!_disposed)
        {
            var s = _lib.archrpc_wait((archrpc_host*)_host, PumpWaitMs);
            if (s == ARCHRPC_TIMEOUT)
            {
                continue;
            }

            uint n = 0;
            if (s == ARCHRPC_OK)
            {
                fixed (archrpc_completion* p = batch)
                {
                    s = _lib.archrpc_poll((archrpc_host*)_host, p, PollBatch, &n);
                    // The bytes are the library's until the next poll: each delivery copies them.
                    for (var i = 0; i < n && s == ARCHRPC_OK; i++)
                    {
                        Deliver(p[i]);
                    }
                }
            }

            if (s != ARCHRPC_OK)
            {
                var failure = Failed("archrpc_poll", s);
                foreach (var call in _running.Values)
                {
                    call.End(failure);
                }

                _running.Clear();
                return;
            }
        }
    }

    private unsafe void Deliver(in archrpc_completion c)
    {
        if (!_running.TryGetValue(c.tag, out var call))
        {
            return;
        }

        if (c.kind == ARCHRPC_MESSAGE)
        {
            call.Message(new ReadOnlySpan<byte>(c.message, checked((int)c.message_len)).ToArray());
        }
        else if (c.kind == ARCHRPC_END)
        {
            _running.TryRemove(c.tag, out _);
            call.End(c.grpc_status == 0
                ? null
                : new RpcException((RpcStatus)(uint)c.grpc_status, Text(c.detail, c.detail_len)));
        }
    }

    /// <summary>One call: its handle, guarded so one thread at a time uses it, and its incoming messages.</summary>
    private sealed class NativeCall : IRpcCall
    {
        private readonly NativeRpcChannel _channel;
        private readonly ulong _tag;
        private readonly CancellationToken _startToken;
        private readonly CancellationTokenRegistration _onStartCancel;
        private readonly Channel<byte[]> _incoming =
            Channel.CreateUnbounded<byte[]>(new UnboundedChannelOptions { SingleReader = true, SingleWriter = true });

        private readonly object _gate = new();
        /// <summary>The call handle, an <c>archrpc_call*</c>; zero until <c>archrpc_call_start</c> returns.</summary>
        private nint _handle;
        private bool _cancelRequested;
        private bool _closed;
        private bool _released;
        private volatile bool _ended;
        private RpcException? _failure;

        public NativeCall(NativeRpcChannel channel, ulong tag, CancellationToken startToken)
        {
            _channel = channel;
            _tag = tag;
            _startToken = startToken;
            _onStartCancel = startToken.Register(Cancel);
        }

        private ArchRpcLibrary Lib => _channel._lib;

        /// <summary>The handle <c>archrpc_call_start</c> gave; a cancel asked for before it arrived is applied now.</summary>
        public unsafe void Attach(nint handle)
        {
            lock (_gate)
            {
                _handle = handle;
                if (_cancelRequested && !_ended)
                {
                    _ = Lib.archrpc_call_cancel((archrpc_call*)handle);
                }
            }
        }

        /// <summary>The call never started.</summary>
        public void Forget() => _onStartCancel.Dispose();

        public void Message(byte[] message) => _incoming.Writer.TryWrite(message);

        /// <summary>The call ended: with <paramref name="failure"/>, or OK when it is null.</summary>
        public void End(RpcException? failure)
        {
            _failure = failure;
            _ended = true;
            _incoming.Writer.TryComplete();
        }

        public async ValueTask SendAsync(ReadOnlyMemory<byte> message, CancellationToken cancellationToken)
        {
            cancellationToken.ThrowIfCancellationRequested();
            if ((ulong)message.Length > ARCHRPC_MAX_MESSAGE_BYTES)
            {
                throw new RpcException(
                    RpcStatus.ResourceExhausted,
                    $"a message of {message.Length} bytes is over the limit of {ARCHRPC_MAX_MESSAGE_BYTES}");
            }

            var s = Send(message.Span);
            if (s == ARCHRPC_OK)
            {
                return;
            }

            if (_ended)
            {
                // The service ended the call: its status says why.
                while (await ReceiveAsync(cancellationToken).ConfigureAwait(false) is not null)
                {
                }

                throw new RpcException(RpcStatus.Internal, "the server ended the call before the request");
            }

            throw _channel.Failed("archrpc_call_send", s);
        }

        /// <summary><c>archrpc_call_send</c> under the gate; <c>ARCHRPC_MISUSE</c> once the call has ended.</summary>
        private unsafe int Send(ReadOnlySpan<byte> message)
        {
            lock (_gate)
            {
                ObjectDisposedException.ThrowIf(_released, this);
                if (_closed)
                {
                    throw new RpcException(RpcStatus.Internal, "the request side is closed");
                }

                if (_ended)
                {
                    return ARCHRPC_MISUSE;
                }

                fixed (byte* p = message)
                {
                    return Lib.archrpc_call_send((archrpc_call*)_handle, p, (ulong)message.Length);
                }
            }
        }

        public unsafe ValueTask CloseAsync(CancellationToken cancellationToken)
        {
            lock (_gate)
            {
                ObjectDisposedException.ThrowIf(_released, this);
                if (!_closed && !_ended)
                {
                    _closed = true;
                    // MISUSE here means the call ended meanwhile; the end completion carries its status.
                    _ = Lib.archrpc_call_close((archrpc_call*)_handle);
                }

                _closed = true;
            }

            return ValueTask.CompletedTask;
        }

        public async ValueTask<byte[]?> ReceiveAsync(CancellationToken cancellationToken)
        {
            try
            {
                while (true)
                {
                    if (_incoming.Reader.TryRead(out var m))
                    {
                        return m;
                    }

                    if (_incoming.Reader.Completion.IsCompleted)
                    {
                        return _failure is { } f ? throw f : null;
                    }

                    using var linked = CancellationTokenSource.CreateLinkedTokenSource(cancellationToken, _startToken);
                    if (!await _incoming.Reader.WaitToReadAsync(linked.Token).ConfigureAwait(false))
                    {
                        return _failure is { } f ? throw f : null;
                    }
                }
            }
            catch (OperationCanceledException) when (cancellationToken.IsCancellationRequested || _startToken.IsCancellationRequested)
            {
                Cancel();
                throw;
            }
        }

        /// <summary>Cancels the call in the service (<c>archrpc_call_cancel</c>), unless it has ended.</summary>
        private unsafe void Cancel()
        {
            lock (_gate)
            {
                if (_released || _ended)
                {
                    return;
                }

                if (_handle == 0)
                {
                    _cancelRequested = true;
                    return;
                }

                _ = Lib.archrpc_call_cancel((archrpc_call*)_handle);
            }
        }

        /// <summary>Releases the handle once; a call that has not ended is cancelled first, by the library.</summary>
        public unsafe void Release()
        {
            lock (_gate)
            {
                if (_released)
                {
                    return;
                }

                _released = true;
                if (_handle != 0)
                {
                    _ = Lib.archrpc_call_release((archrpc_call*)_handle);
                }
            }

            _channel._unreleased.TryRemove(_tag, out _);
        }

        public ValueTask DisposeAsync()
        {
            _onStartCancel.Dispose();
            Release();
            return ValueTask.CompletedTask;
        }
    }
}

/// <summary>Registers the native transport on a binding table.</summary>
public static class NativeRpcBindings
{
    /// <summary>
    /// Makes each native binding a <see cref="NativeRpcChannel"/> on its library. A library that serves no method of
    /// the bound service is refused with <see cref="RpcBindingException"/> when the channel is made.
    /// </summary>
    public static RpcBindings UseNativeRpc(this RpcBindings bindings, NativeRpcChannelOptions? options = null)
    {
        ArgumentNullException.ThrowIfNull(bindings);
        bindings.NativeChannels = (service, libraryPath) =>
        {
            var channel = new NativeRpcChannel(libraryPath, options);
            if (!channel.Serves(service))
            {
                channel.Dispose();
                throw new RpcBindingException(
                    service, $"the native library {libraryPath} serves no method of `{service}`");
            }

            return channel;
        };
        return bindings;
    }
}
