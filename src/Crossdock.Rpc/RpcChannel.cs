using System.Net;
using System.Net.Http.Headers;
using System.Threading.Channels;

namespace Crossdock.Rpc;

/// <summary>A channel's limits.</summary>
public sealed record RpcChannelOptions
{
    /// <summary>The largest message sent or received; a larger one is <c>RESOURCE_EXHAUSTED</c>. 4 MiB by default.</summary>
    public int MaxMessageBytes { get; init; } = WireCodec.DefaultMaxMessageBytes;
}

/// <summary>
/// The client side of the RPC protocol over HTTP/2 (decision 50; wiki ARCH-RPC-Format): one HTTP/2 stream per call,
/// on cleartext HTTP/2 with prior knowledge (<c>http://</c>) or on TLS (<c>https://</c>). It sends
/// <c>application/grpc+cxw</c> requests and reads the status from the trailers, or from the header section of a
/// Trailers-Only response. A port of Rust's <c>arch_rpc::RpcChannel</c>, with the same statuses and messages, except
/// that a cancelled <see cref="CancellationToken"/> throws <see cref="OperationCanceledException"/> (decision 51).
/// </summary>
/// <remarks>
/// <c>crossdock-identity</c> is sent only when its bytes are visible ASCII (0x21 to 0x7E): .NET header values are
/// text. Any other identity is refused with <c>INVALID_ARGUMENT</c> before the call starts.
/// </remarks>
public sealed class RpcChannel : IRpcChannel, IDisposable
{
    private const string GrpcCxw = "application/grpc+cxw";

    private readonly HttpMessageInvoker _invoker;
    private readonly bool _ownsInvoker;
    private readonly Uri _base;
    private readonly RpcChannelOptions _options;

    /// <summary>A channel to <paramref name="baseAddress"/> (scheme, host and port) on its own connection pool.</summary>
    public RpcChannel(Uri baseAddress, RpcChannelOptions? options = null)
        : this(new HttpMessageInvoker(new SocketsHttpHandler { UseProxy = false, AllowAutoRedirect = false }), baseAddress, options)
    {
        _ownsInvoker = true;
    }

    /// <summary>A channel that sends its requests through <paramref name="invoker"/>, which the caller owns.</summary>
    public RpcChannel(HttpMessageInvoker invoker, Uri baseAddress, RpcChannelOptions? options = null)
    {
        _invoker = invoker;
        _base = baseAddress;
        _options = options ?? new RpcChannelOptions();
    }

    public void Dispose()
    {
        if (_ownsInvoker)
        {
            _invoker.Dispose();
        }
    }

    public ValueTask<IRpcCall> StartAsync(CallStart start, CancellationToken cancellationToken)
    {
        cancellationToken.ThrowIfCancellationRequested();
        var scope = RpcScope.Current;
        var req = new HttpRequestMessage(HttpMethod.Post, new Uri(_base, start.Path))
        {
            Version = HttpVersion.Version20,
            VersionPolicy = HttpVersionPolicy.RequestVersionExact,
        };
        req.Headers.TryAddWithoutValidation("te", "trailers");
        TimeSpan? left = null;
        if (scope.Deadline is { } d)
        {
            left = d.Remaining;
            if (left <= TimeSpan.Zero)
            {
                req.Dispose();
                throw new RpcException(RpcStatus.DeadlineExceeded, "the deadline passed before the call started");
            }

            req.Headers.TryAddWithoutValidation("grpc-timeout", Frame.FormatTimeout(left.Value));
        }

        var m = scope.Metadata;
        if (m.TraceParent is { } t)
        {
            req.Headers.TryAddWithoutValidation("traceparent", t.Text);
        }

        if (m.Identity is { } id)
        {
            if (id.Any(b => b is < 0x21 or > 0x7e))
            {
                req.Dispose();
                throw new RpcException(
                    RpcStatus.InvalidArgument, "this client sends crossdock-identity only as visible ASCII");
            }

            req.Headers.TryAddWithoutValidation("crossdock-identity", System.Text.Encoding.ASCII.GetString(id));
        }

        if (start.IdempotencyKey is { } key)
        {
            req.Headers.TryAddWithoutValidation("idempotency-key", RpcMetadata.IdempotencyKeyText(key));
        }

        if (m.Priority.Text is { } p)
        {
            req.Headers.TryAddWithoutValidation("priority", p);
        }

        var content = new DuplexContent();
        req.Content = content;
        req.Content.Headers.TryAddWithoutValidation("content-type", GrpcCxw);
        IRpcCall call = new ClientCall(this, req, content, left, cancellationToken);
        return ValueTask.FromResult(call);
    }

    /// <summary>The status in a header section or trailers: null if there is no <c>grpc-status</c>.</summary>
    private static RpcException? StatusIn(HttpHeaders h, out bool found)
    {
        found = false;
        if (!h.NonValidated.TryGetValues("grpc-status", out var values))
        {
            return null;
        }

        found = true;
        var raw = values.ToString();
        if (raw.Length is 0 or > 10 || !raw.All(char.IsAsciiDigit) || !uint.TryParse(raw, out var code))
        {
            return new RpcException(RpcStatus.Internal, $"grpc-status {RustDebug(raw)} is not a number");
        }

        if (code == 0)
        {
            return null;
        }

        var message = h.NonValidated.TryGetValues("grpc-message", out var mv) ? StatusText.PercentDecode(mv.ToString()) : "";
        return new RpcException((RpcStatus)code, message);
    }

    /// <summary>A string as Rust's <c>{:?}</c> writes it, so messages match the Rust client's.</summary>
    private static string RustDebug(string s) => "\"" + s.Replace("\\", "\\\\").Replace("\"", "\\\"") + "\"";

    /// <summary>
    /// The request's content: the messages the client sends, written as they come and flushed one by one, so the
    /// request streams. <see cref="ClientCall.CloseAsync"/> ends it with END_STREAM.
    /// </summary>
    private sealed class DuplexContent : HttpContent
    {
        private readonly Channel<(byte[] Framed, TaskCompletionSource Sent)> _queue =
            Channel.CreateUnbounded<(byte[], TaskCompletionSource)>(new UnboundedChannelOptions { SingleReader = true });

        public async Task SendAsync(byte[] framed)
        {
            var sent = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
            if (!_queue.Writer.TryWrite((framed, sent)))
            {
                throw new ChannelClosedException();
            }

            await sent.Task.ConfigureAwait(false);
        }

        public void Close() => _queue.Writer.TryComplete();

        /// <summary>Fails every pending and later send: the stream is gone.</summary>
        public void Fail(Exception e)
        {
            _queue.Writer.TryComplete(e);
            while (_queue.Reader.TryRead(out var item))
            {
                item.Sent.TrySetException(e);
            }
        }

        protected override async Task SerializeToStreamAsync(Stream stream, TransportContext? context, CancellationToken cancellationToken)
        {
            try
            {
                while (await _queue.Reader.WaitToReadAsync(cancellationToken).ConfigureAwait(false))
                {
                    while (_queue.Reader.TryRead(out var item))
                    {
                        try
                        {
                            await stream.WriteAsync(item.Framed, cancellationToken).ConfigureAwait(false);
                            await stream.FlushAsync(cancellationToken).ConfigureAwait(false);
                            item.Sent.TrySetResult();
                        }
                        catch (Exception e)
                        {
                            item.Sent.TrySetException(e);
                            throw;
                        }
                    }
                }
            }
            catch (Exception e)
            {
                Fail(e);
                throw;
            }
        }

        protected override Task SerializeToStreamAsync(Stream stream, TransportContext? context) =>
            SerializeToStreamAsync(stream, context, CancellationToken.None);

        protected override bool TryComputeLength(out long length)
        {
            length = 0;
            return false;
        }
    }

    /// <summary>The client's end of a call.</summary>
    private sealed class ClientCall : IRpcCall
    {
        private readonly RpcChannel _channel;
        private readonly DuplexContent _content;
        private readonly CancellationTokenSource _deadline = new();
        private readonly CancellationToken _startToken;
        private readonly CancellationTokenSource _request;
        private readonly Deframer _deframer;
        private readonly byte[] _buffer = new byte[16 * 1024];
        private Task<HttpResponseMessage>? _pending;
        private HttpResponseMessage? _response;
        private Stream? _body;
        private bool _finished;
        private bool _closed;

        public ClientCall(RpcChannel channel, HttpRequestMessage req, DuplexContent content, TimeSpan? left, CancellationToken startToken)
        {
            _channel = channel;
            _content = content;
            _startToken = startToken;
            _deframer = new Deframer(channel._options.MaxMessageBytes);
            if (left is { } l)
            {
                _deadline.CancelAfter(l);
            }

            // The request runs until the call ends: a deadline or a cancel of the token the call started with resets
            // the stream with CANCEL.
            _request = CancellationTokenSource.CreateLinkedTokenSource(_deadline.Token, startToken);
            _pending = channel._invoker.SendAsync(req, _request.Token);
            _pending.ContinueWith(
                t =>
                {
                    if (!t.IsCompletedSuccessfully)
                    {
                        _content.Fail(new IOException("the request ended"));
                    }
                },
                TaskScheduler.Default);
        }

        public async ValueTask SendAsync(ReadOnlyMemory<byte> message, CancellationToken cancellationToken)
        {
            var max = _channel._options.MaxMessageBytes;
            if (message.Length > max)
            {
                throw new RpcException(
                    RpcStatus.ResourceExhausted, $"a message of {message.Length} bytes is over the limit of {max}");
            }

            if (_closed || _finished)
            {
                throw new RpcException(RpcStatus.Internal, "the request side is closed");
            }

            var framed = Frame.Message(message.Span);
            try
            {
                await Guard(_content.SendAsync(framed), cancellationToken).ConfigureAwait(false);
            }
            catch (Exception e) when (e is not RpcException and not OperationCanceledException)
            {
                // The stream is gone: the server ended the call. Its status says why.
                _closed = true;
                while (await ReceiveAsync(cancellationToken).ConfigureAwait(false) is not null)
                {
                }

                throw new RpcException(RpcStatus.Internal, "the server ended the call before the request");
            }
        }

        public ValueTask CloseAsync(CancellationToken cancellationToken)
        {
            _closed = true;
            _content.Close();
            return ValueTask.CompletedTask;
        }

        public async ValueTask<byte[]?> ReceiveAsync(CancellationToken cancellationToken)
        {
            if (_finished)
            {
                return null;
            }

            try
            {
                if (_response is null)
                {
                    await HeadAsync(cancellationToken).ConfigureAwait(false);

                    // Trailers-Only: the status is in the header section and there is no content.
                    var only = StatusIn(_response!.Headers, out var found);
                    if (found)
                    {
                        End();
                        return only is null ? null : throw only;
                    }

                    _body = await Guard(_response.Content.ReadAsStreamAsync(cancellationToken), cancellationToken).ConfigureAwait(false);
                }

                while (true)
                {
                    if (_deframer.Next() is { } m)
                    {
                        return m;
                    }

                    var n = await Guard(_body!.ReadAsync(_buffer, cancellationToken).AsTask(), cancellationToken).ConfigureAwait(false);
                    if (n > 0)
                    {
                        _deframer.Push(_buffer.AsSpan(0, n));
                        continue;
                    }

                    var resp = _response!;
                    _deframer.Finish();
                    var status = StatusIn(resp.TrailingHeaders, out var inTrailers);
                    End();
                    if (!inTrailers)
                    {
                        throw new RpcException(RpcStatus.Internal, "the reply ended without grpc-status");
                    }

                    return status is null ? null : throw status;
                }
            }
            catch (RpcException)
            {
                End();
                throw;
            }
            catch (OperationCanceledException) when (cancellationToken.IsCancellationRequested || _startToken.IsCancellationRequested)
            {
                End();
                throw;
            }
            catch (OperationCanceledException) when (_deadline.IsCancellationRequested)
            {
                End();
                throw new RpcException(RpcStatus.DeadlineExceeded, "the deadline passed");
            }
            catch (Exception e)
            {
                End();
                throw Failure(e);
            }
        }

        /// <summary>Waits for the response's header section, and checks its status and content type.</summary>
        private async Task HeadAsync(CancellationToken ct)
        {
            var pending = _pending ?? throw new RpcException(RpcStatus.Internal, "the call has ended");
            var resp = await Guard(pending, ct).ConfigureAwait(false);
            _pending = null;
            _response = resp;
            if (resp.StatusCode != HttpStatusCode.OK)
            {
                var code = (int)resp.StatusCode;
                throw new RpcException(StatusText.FromHttp(code), $"the server answered HTTP {code}");
            }

            string? ct_ = resp.Content.Headers.NonValidated.TryGetValues("content-type", out var v)
                ? v.ToString().Split(';')[0].Trim().ToLowerInvariant()
                : null;
            if (ct_ != GrpcCxw)
            {
                var shown = ct_ is null ? "None" : $"Some({RustDebug(ct_)})";
                throw new RpcException(RpcStatus.Unknown, $"the reply's content type is {shown}, not {GrpcCxw}");
            }
        }

        /// <summary>Waits for <paramref name="task"/>, or throws when the deadline passes or the token is cancelled.</summary>
        private async Task<T> Guard<T>(Task<T> task, CancellationToken ct)
        {
            await Guard((Task)task, ct).ConfigureAwait(false);
            return await task.ConfigureAwait(false);
        }

        private async Task Guard(Task task, CancellationToken ct)
        {
            if (task.IsCompleted)
            {
                await task.ConfigureAwait(false);
                return;
            }

            using var linked = CancellationTokenSource.CreateLinkedTokenSource(ct, _deadline.Token, _startToken);
            try
            {
                await task.WaitAsync(linked.Token).ConfigureAwait(false);
            }
            catch (OperationCanceledException) when (!ct.IsCancellationRequested && !_startToken.IsCancellationRequested && _deadline.IsCancellationRequested)
            {
                End();
                throw new RpcException(RpcStatus.DeadlineExceeded, "the deadline passed");
            }
            catch (OperationCanceledException) when (ct.IsCancellationRequested || _startToken.IsCancellationRequested)
            {
                End();
                throw;
            }
        }

        /// <summary>The status of a failure of the HTTP/2 stream or connection.</summary>
        private static RpcException Failure(Exception e)
        {
            for (var x = e; x is not null; x = x.InnerException)
            {
                if (x is HttpProtocolException p)
                {
                    return new RpcException(
                        StatusText.ResetStatus(p.ErrorCode), $"the server reset the stream with error code {p.ErrorCode}");
                }
            }

            return e switch
            {
                HttpRequestException h => new RpcException(RpcStatus.Unavailable, h.Message),
                IOException => new RpcException(RpcStatus.Unavailable, "the connection closed before the call ended"),
                _ => new RpcException(RpcStatus.Internal, e.Message),
            };
        }

        /// <summary>Ends the call locally; a stream still open is reset with CANCEL.</summary>
        private void End()
        {
            if (_finished)
            {
                return;
            }

            _finished = true;
            _content.Fail(new IOException("the call has ended"));
            _body?.Dispose();
            _response?.Dispose();
            _response = null;
            if (!_deadline.IsCancellationRequested && _pending is not null)
            {
                // The response never arrived: cancel the request.
                _deadline.Cancel();
            }
        }

        public ValueTask DisposeAsync()
        {
            End();
            _request.Dispose();
            _deadline.Dispose();
            return ValueTask.CompletedTask;
        }
    }
}
