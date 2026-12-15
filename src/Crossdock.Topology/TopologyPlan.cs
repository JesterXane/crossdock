using System.Runtime.InteropServices;
using System.Text;

namespace Crossdock.Topology;

/// <summary>
/// One unit's plan (wiki ARCH-Topology-Format, "The plan"): its own address and data folder, the router's address and
/// every other unit's address.
/// </summary>
/// <param name="Topology">The topology's name.</param>
/// <param name="Unit">The unit's service name.</param>
/// <param name="Listen">The address the unit listens on, <c>host:port</c>.</param>
/// <param name="Data">The unit's absolute data folder, or <c>null</c> when it has none.</param>
/// <param name="Router">The router's address.</param>
/// <param name="Peers">Every other unit's address, by service name.</param>
public sealed record TopologyPlan(
    string Topology,
    string Unit,
    string Listen,
    string? Data,
    string Router,
    IReadOnlyDictionary<string, string> Peers)
{
    /// <summary>The environment variable that names the manifest.</summary>
    public const string TopologyVariable = "CROSSDOCK_TOPOLOGY";

    /// <summary>The environment variable that names the unit.</summary>
    public const string UnitVariable = "CROSSDOCK_UNIT";

    /// <summary>The environment variable that names the native library, ahead of the host's own folder.</summary>
    public const string NativeVariable = "CROSSDOCK_TOPOLOGY_NATIVE";

    /// <summary>
    /// The rpc/1 address of the peer unit <paramref name="service"/>: <c>http://&lt;address&gt;</c>, HTTP/2 with prior
    /// knowledge. A host passes it to <c>RpcBindings.Remote</c> for each contract it consumes from that peer.
    /// </summary>
    /// <exception cref="TopologyException">The topology has no unit for <paramref name="service"/>.</exception>
    public Uri PeerUri(string service) =>
        Peers.TryGetValue(service, out var address)
            ? new Uri($"http://{address}")
            : throw new TopologyException($"the topology {Topology} has no unit {service} besides {Unit}");

    /// <summary>The plan of the unit <see cref="UnitVariable"/> names in the manifest <see cref="TopologyVariable"/> names.</summary>
    /// <exception cref="TopologyException">A variable is missing, the library cannot be loaded, or the manifest is refused.</exception>
    public static TopologyPlan FromEnvironment()
    {
        var manifest = Environment.GetEnvironmentVariable(TopologyVariable);
        var unit = Environment.GetEnvironmentVariable(UnitVariable);
        if (string.IsNullOrEmpty(manifest) || string.IsNullOrEmpty(unit))
        {
            throw new TopologyException(
                $"{TopologyVariable} and {UnitVariable} must name the topology manifest and this host's unit; `arch-topology up` sets both");
        }
        return Load(manifest, unit);
    }

    /// <summary>The plan of <paramref name="unit"/> in the manifest at <paramref name="manifest"/>, read by the native library.</summary>
    /// <exception cref="TopologyException">The library cannot be loaded, or the manifest is refused: the message is the manifest's located error.</exception>
    public static TopologyPlan Load(string manifest, string unit) => Parse(Native.Plan(manifest, unit));

    /// <summary>Parses <c>plan/1</c> text.</summary>
    /// <exception cref="TopologyException">The text is not a valid <c>plan/1</c> text.</exception>
    public static TopologyPlan Parse(string text)
    {
        var lines = (text.EndsWith('\n') ? text[..^1] : text).Split('\n');
        var i = 0;
        string Take(string key)
        {
            if (i >= lines.Length || !lines[i].StartsWith(key + " ", StringComparison.Ordinal))
            {
                throw new TopologyException($"plan line {i + 1}: expected `{key} <value>`");
            }
            return lines[i++][(key.Length + 1)..];
        }
        if (Take("plan") != "1")
        {
            throw new TopologyException("plan line 1: this reader knows plan 1 only");
        }
        var topology = Take("topology");
        var unit = Take("unit");
        var listen = Take("listen");
        string? data = i < lines.Length && lines[i].StartsWith("data ", StringComparison.Ordinal) ? Take("data") : null;
        var router = Take("router");
        var peers = new SortedDictionary<string, string>(StringComparer.Ordinal);
        while (i < lines.Length)
        {
            var peer = Take("peer");
            var space = peer.IndexOf(' ', StringComparison.Ordinal);
            if (space <= 0 || !peers.TryAdd(peer[..space], peer[(space + 1)..]))
            {
                throw new TopologyException($"plan line {i}: expected `peer <service> <address>` with a new service");
            }
        }
        return new TopologyPlan(topology, unit, listen, data, router, peers);
    }
}

/// <summary>The topology could not be read: the message says why, with the manifest's location when it has one.</summary>
public sealed class TopologyException(string message) : Exception(message);

/// <summary>The native library, loaded once per process (wiki ARCH-Topology-FFI-Format, "Packaging").</summary>
internal static unsafe class Native
{
    private static readonly Lazy<ArchTopoLibrary> Library = new(Open);

    private static ArchTopoLibrary Open()
    {
        var name = OperatingSystem.IsWindows() ? "arch_topology_ffi.dll" : "libarch_topology_ffi.so";
        var path = Environment.GetEnvironmentVariable(TopologyPlan.NativeVariable);
        if (string.IsNullOrEmpty(path))
        {
            path = Path.Combine(AppContext.BaseDirectory, name);
        }
        if (!NativeLibrary.TryLoad(path, out var handle))
        {
            throw new TopologyException($"cannot load the topology library {path}");
        }
        var lib = new ArchTopoLibrary(handle);
        var version = lib.archtopo_abi_version();
        uint major = version >> 16, minor = version & 0xFFFF;
        if (major != ArchTopoNative.ARCHTOPO_ABI_MAJOR || minor < ArchTopoNative.ARCHTOPO_ABI_MINOR)
        {
            throw new TopologyException(
                $"the topology library is FFI {major}.{minor}; this reader needs {ArchTopoNative.ARCHTOPO_ABI_MAJOR}.{ArchTopoNative.ARCHTOPO_ABI_MINOR}");
        }
        return lib;
    }

    /// <summary>Calls <c>archtopo_plan</c>: the plan text, or a <see cref="TopologyException"/> with the error line.</summary>
    public static string Plan(string manifest, string unit)
    {
        var lib = Library.Value;
        var m = Encoding.UTF8.GetBytes(manifest);
        var u = Encoding.UTF8.GetBytes(unit);
        var text = new archtopo_text { size = (uint)sizeof(archtopo_text) };
        int status;
        fixed (byte* mp = m)
        fixed (byte* up = u)
        {
            status = lib.archtopo_plan(mp, (ulong)m.Length, up, (ulong)u.Length, &text);
        }
        if (status != ArchTopoNative.ARCHTOPO_OK && status != ArchTopoNative.ARCHTOPO_ERROR)
        {
            throw new TopologyException($"archtopo_plan returned status {status}");
        }
        string result;
        try
        {
            result = Encoding.UTF8.GetString(text.text, checked((int)text.text_len));
        }
        finally
        {
            lib.archtopo_free(&text);
        }
        return status == ArchTopoNative.ARCHTOPO_OK ? result : throw new TopologyException(result);
    }
}
