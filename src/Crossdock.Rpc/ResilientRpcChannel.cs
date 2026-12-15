using Crossdock.Resilience;

namespace Crossdock.Rpc;

/// <summary>
/// An <see cref="IRpcChannel"/> that runs every call through one dependency's pipeline (wiki
/// ARCH-Resilience-Policy-Format, "Where the pipeline runs"; decision 30): a port of Rust's
/// <c>arch_resilience::ResilientChannel</c>. A generated client takes it like any channel:
/// <code>
/// var pim = new ItemCatalogClient(new ResilientRpcChannel(rpc, new ResilienceDependency("pim", Policies.Standard)));
/// </code>
/// The pipeline decides; this class only does what it says. Every call is treated as a possible stream: its first
/// received message ends the pipeline's part (the breaker records a success, the attempt timeout stops) and the permit
/// is held until the call ends. The messages a call sends are kept, up to the rpc/1 message size limit in all, and
/// sent again on a retry; a call that sent more is not retried. An attempt that the attempt timeout ends is disposed,
/// which resets its stream with CANCEL (wiki ARCH-RPC-Format).
/// </summary>
public sealed class ResilientRpcChannel(IRpcChannel inner, ResilienceDependency dependency) : IRpcChannel
{
    public ResilienceDependency Dependency { get; } = dependency;

    public async ValueTask<IRpcCall> StartAsync(CallStart start, CancellationToken cancellationToken)
    {
        cancellationToken.ThrowIfCancellationRequested();
        TimeSpan? left = RpcScope.Current?.Deadline is { } d ? d.Remaining : null;
        var call = new ResilientCall(inner, Dependency, start, Dependency.BeginCall(left, stream: true), cancellationToken);
        try
        {
            // A first attempt that is sent at once is opened now, so the caller's messages go straight out.
            await call.HandleAsync().ConfigureAwait(false);
            return call;
        }
        catch
        {
            await call.DisposeAsync().ConfigureAwait(false);
            throw;
        }
    }

    /// <summary>The gRPC code of a status.</summary>
    internal static uint Code(RpcStatus s) => (uint)s;

    /// <summary>The pipeline's reading of an attempt's pushback: none, a wait, or "do not retry" when negative.</summary>
    internal static Pushback? PushbackOf(RpcException f) => f.PushbackMs switch
    {
        null => null,
        < 0 => Pushback.DoNotRetry,
        { } ms => Pushback.Wait((uint)ms),
    };

    private sealed class ResilientCall(
        IRpcChannel inner, ResilienceDependency dependency, CallStart start, ResilienceDependency.PipelineCall pipeline,
        CancellationToken startToken) : IRpcCall
    {
        private readonly List<byte[]> _sent = [];
        private long _sentBytes;
        private bool _replayable = true;
        private bool _closed;
        private bool _gotMessage;
        private bool _finished;
        private int _attempt;
        private IRpcCall? _current;
        private Task<byte[]?>? _receiving;
        private RpcException? _last;
        private readonly CancellationTokenRegistration _onCancel = startToken.Register(pipeline.Cancel);

        /// <summary>
        /// Acts on this call's lines. Returns true when the call ended with OK; throws when it ended otherwise.
        /// </summary>
        public async Task<bool> HandleAsync()
        {
            while (pipeline.TryTake(out var e))
            {
                switch (e.Kind)
                {
                    case EmitKind.Attempt:
                        _attempt = e.N;
                        await OpenAsync().ConfigureAwait(false);
                        break;
                    case EmitKind.Timeout:
                        await DropAsync().ConfigureAwait(false);
                        _last = null;
                        break;
                    case EmitKind.Reject:
                        await FinishAsync().ConfigureAwait(false);
                        throw new RpcException((RpcStatus)ResilienceNames.Status(e.Reason),
                            $"{ResilienceNames.Name(e.Reason)}: the call to {dependency.Dependency} was not sent");
                    case EmitKind.Done:
                        await FinishAsync().ConfigureAwait(false);
                        if (e.Status == GrpcCode.Ok)
                            return true;
                        if (e.Status == GrpcCode.Cancelled && startToken.IsCancellationRequested)
                            throw new OperationCanceledException(startToken);
                        if (_last is { } last && Code(last.Status) == e.Status && !e.BudgetExhausted)
                            throw last;
                        var why = e.BudgetExhausted ? " (retry budget exhausted)" : "";
                        throw new RpcException((RpcStatus)e.Status, $"the call to {dependency.Dependency} failed{why}");
                }
            }
            return false;
        }

        private async Task FinishAsync()
        {
            _finished = true;
            await DropAsync().ConfigureAwait(false);
        }

        private async Task DropAsync()
        {
            var c = _current;
            _current = null;
            if (_receiving is { } r)
            {
                _receiving = null;
                _ = r.ContinueWith(static t => _ = t.Exception, CancellationToken.None,
                    TaskContinuationOptions.OnlyOnFaulted, TaskScheduler.Default);
            }
            if (c is not null)
                await c.DisposeAsync().ConfigureAwait(false);
        }

        /// <summary>Opens the current attempt and sends it what the call has sent so far.</summary>
        private async Task OpenAsync()
        {
            IRpcCall? call = null;
            try
            {
                call = await inner.StartAsync(start, startToken).ConfigureAwait(false);
                foreach (var m in _sent)
                    await call.SendAsync(m, startToken).ConfigureAwait(false);
                if (_closed)
                    await call.CloseAsync(startToken).ConfigureAwait(false);
                _current = call;
            }
            catch (RpcException f)
            {
                if (call is not null)
                    await call.DisposeAsync().ConfigureAwait(false);
                AttemptFailed(f);
            }
        }

        private void AttemptFailed(RpcException f)
        {
            // The failed attempt is disposed, so its stream is reset rather than left open on the connection.
            var failed = _current;
            _current = null;
            _receiving = null;
            if (failed is not null)
                _ = failed.DisposeAsync().AsTask().ContinueWith(static t => _ = t.Exception, CancellationToken.None,
                    TaskContinuationOptions.OnlyOnFaulted, TaskScheduler.Default);
            if (startToken.IsCancellationRequested)
            {
                pipeline.Cancel();
                return;
            }
            _last = f;
            pipeline.Ended(_attempt, Code(f.Status), _replayable ? PushbackOf(f) : Pushback.DoNotRetry);
        }

        public async ValueTask SendAsync(ReadOnlyMemory<byte> message, CancellationToken cancellationToken)
        {
            if (_finished)
                throw new RpcException(RpcStatus.Internal, "the call has ended");
            if (_replayable)
            {
                if (_sentBytes + message.Length > WireCodec.DefaultMaxMessageBytes)
                {
                    _replayable = false;
                    _sent.Clear();
                }
                else
                {
                    _sentBytes += message.Length;
                    _sent.Add(message.ToArray());
                }
            }
            if (_current is { } c)
            {
                try
                {
                    await c.SendAsync(message, cancellationToken).ConfigureAwait(false);
                }
                catch (RpcException f)
                {
                    // How the attempt ended is reported by ReceiveAsync.
                    AttemptFailed(f);
                }
            }
        }

        public async ValueTask CloseAsync(CancellationToken cancellationToken)
        {
            _closed = true;
            if (_current is { } c)
            {
                try
                {
                    await c.CloseAsync(cancellationToken).ConfigureAwait(false);
                }
                catch (RpcException f)
                {
                    AttemptFailed(f);
                }
            }
        }

        public async ValueTask<byte[]?> ReceiveAsync(CancellationToken cancellationToken)
        {
            using var onCancel = cancellationToken.Register(pipeline.Cancel);
            while (true)
            {
                if (_finished)
                    return null;
                if (await HandleAsync().ConfigureAwait(false))
                    return null;
                var signal = pipeline.WaitAsync();
                if (_current is not { } c)
                {
                    await signal.ConfigureAwait(false);
                    continue;
                }
                var receiving = _receiving ??= c.ReceiveAsync(cancellationToken).AsTask();
                if (await Task.WhenAny(receiving, signal).ConfigureAwait(false) != receiving)
                    continue;
                _receiving = null;
                byte[]? m;
                try
                {
                    m = await receiving.ConfigureAwait(false);
                }
                catch (RpcException f)
                {
                    AttemptFailed(f);
                    continue;
                }
                if (m is not null)
                {
                    if (!_gotMessage)
                    {
                        _gotMessage = true;
                        pipeline.FirstMessage(_attempt);
                    }
                    return m;
                }
                _current = null;
                await c.DisposeAsync().ConfigureAwait(false);
                pipeline.Ended(_attempt, GrpcCode.Ok, null);
            }
        }

        public async ValueTask DisposeAsync()
        {
            await _onCancel.DisposeAsync().ConfigureAwait(false);
            pipeline.Dispose();
            await DropAsync().ConfigureAwait(false);
        }
    }
}
