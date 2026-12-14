namespace Crossdock.Rpc;

/// <summary>How one service is reached (ARCH 8, decision 11; wiki ARCH-Contract-IDL-Format, "Location transparency").</summary>
public abstract record RpcBinding
{
    private RpcBinding()
    {
    }

    /// <summary>The in-process adapter over the implementation registered in the same host.</summary>
    public sealed record Local : RpcBinding;

    /// <summary>The generated client over HTTP/2 to <paramref name="Address"/>.</summary>
    public sealed record Remote(Uri Address, RpcChannelOptions Options) : RpcBinding;

    /// <summary>
    /// The generated client over a native channel to a Rust service loaded from <paramref name="LibraryPath"/>
    /// (decision 1; wiki ARCH-RPC-FFI-Format). Needs a native channel factory: <c>Crossdock.Rpc.Native</c> sets one.
    /// </summary>
    public sealed record Native(string LibraryPath) : RpcBinding;
}

/// <summary>A service with no binding, or a binding that can't be used: a startup error.</summary>
public sealed class RpcBindingException(string service, string message) : Exception(message)
{
    /// <summary>The service's full name, <c>&lt;package&gt;.&lt;Service&gt;</c>.</summary>
    public string Service { get; } = service;
}

/// <summary>
/// The host's binding table (decision 11): for each service, by its full name <c>&lt;package&gt;.&lt;Service&gt;</c>,
/// whether it is called in-process, remotely or as a native library. The generated <c>Add&lt;Service&gt;</c> reads it
/// when the host's services are registered, so a service with no binding fails at startup, never on its first call.
/// ARCH 9 fills it from the topology manifest.
/// </summary>
public sealed class RpcBindings
{
    private readonly Dictionary<string, RpcBinding> _table = new(StringComparer.Ordinal);

    /// <summary>How the in-process adapters run: the minimum budget and strict mode.</summary>
    public RpcLocalOptions LocalOptions { get; init; } = new();

    /// <summary>
    /// What makes a native channel, from the service's full name and the library path. Null until a native transport
    /// is registered; a native binding without one is a startup error.
    /// </summary>
    public Func<string, string, IRpcChannel>? NativeChannels { get; set; }

    /// <summary>Every binding, by service.</summary>
    public IReadOnlyDictionary<string, RpcBinding> Entries => _table;

    /// <summary>Binds <paramref name="service"/> in-process.</summary>
    public RpcBindings Local(string service) => Set(service, new RpcBinding.Local());

    /// <summary>Binds <paramref name="service"/> to the server at <paramref name="address"/>.</summary>
    public RpcBindings Remote(string service, Uri address, RpcChannelOptions? options = null) =>
        Set(service, new RpcBinding.Remote(address, options ?? new RpcChannelOptions()));

    /// <summary>Binds <paramref name="service"/> to the native library at <paramref name="libraryPath"/>.</summary>
    public RpcBindings Native(string service, string libraryPath) => Set(service, new RpcBinding.Native(libraryPath));

    /// <summary>The binding of <paramref name="service"/>; throws <see cref="RpcBindingException"/> when it has none.</summary>
    public RpcBinding Get(string service) =>
        _table.TryGetValue(service, out var b)
            ? b
            : throw new RpcBindingException(
                service, $"no binding for service `{service}`: add it to the host's binding table as local, remote or native");

    /// <summary>Checks that every one of <paramref name="services"/> has a binding.</summary>
    public void Require(params string[] services)
    {
        foreach (var s in services)
        {
            _ = Get(s);
        }
    }

    /// <summary>
    /// What makes the native channel to <paramref name="service"/>; throws, at startup, when no native transport is
    /// registered.
    /// </summary>
    public Func<IRpcChannel> NativeChannel(string service, RpcBinding.Native binding)
    {
        var make = NativeChannels
            ?? throw new RpcBindingException(
                service,
                $"service `{service}` is bound to the native library {binding.LibraryPath}, but no native transport is registered: call UseNativeRpc on the binding table");
        return () => make(service, binding.LibraryPath);
    }

    private RpcBindings Set(string service, RpcBinding binding)
    {
        ArgumentException.ThrowIfNullOrWhiteSpace(service);
        _table[service] = binding;
        return this;
    }
}
