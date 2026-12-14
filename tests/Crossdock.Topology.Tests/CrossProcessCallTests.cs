using Crossdock.Pim.Contracts.Wire;
using Crossdock.Rpc;

namespace Crossdock.Topology.Tests;

/// <summary>
/// ARCH 9 (JAM-676, decision 17): a cross-process call with the generated client. This test process is the caller,
/// with the orders unit's plan; it calls the PIM host's ItemCatalog over rpc/1 at the address the plan gives for the
/// pim peer. It needs the topology running, so it runs only under <c>arch-topology up topology/full-split.cxt --
/// dotnet test ... --filter Topology=full-split</c>, which sets <c>CROSSDOCK_TOPOLOGY</c>.
/// </summary>
[Trait("Topology", "full-split")]
public sealed class CrossProcessCallTests
{
    [Fact]
    public async Task The_generated_client_calls_the_pim_host_across_processes()
    {
        var manifest = Environment.GetEnvironmentVariable(TopologyPlan.TopologyVariable);
        Assert.False(string.IsNullOrEmpty(manifest), $"{TopologyPlan.TopologyVariable} is not set: run this under arch-topology up");
        var plan = TopologyPlan.Load(manifest!, "orders");

        using var channel = new RpcChannel(plan.PeerUri("pim"));
        var catalog = new ItemCatalogClient(channel);
        var found = await catalog.GetBySkuAsync("HK-1001");

        Assert.True(found.IsSuccess);
        Assert.Equal("HK-1001", found.Value.Sku);

        var missing = await catalog.GetBySkuAsync("NO-SUCH-SKU");
        Assert.False(missing.IsSuccess);
    }
}
