using Crossdock.Topology;

namespace Crossdock.Topology.Tests;

public sealed class TopologyPlanTests
{
    private static string Golden(string name) => Golden(1, name);

    private static string Golden(int version, string name)
    {
        var dir = new DirectoryInfo(AppContext.BaseDirectory);
        while (dir is not null && !File.Exists(Path.Combine(dir.FullName, "Crossdock.slnx")))
        {
            dir = dir.Parent;
        }
        Assert.NotNull(dir);
        return Path.Combine(dir.FullName, "arch", "crates", "arch-topology", "golden", "topology", $"v{version}", name);
    }

    [Fact]
    public void Parses_a_plan_with_data_and_peers()
    {
        var plan = TopologyPlan.Parse(
            "plan 1\ntopology full-split\nunit pim\nlisten 127.0.0.1:8101\ndata /srv/data/pim\nrouter 127.0.0.1:8080\npeer messaging 127.0.0.1:8102\npeer orders 127.0.0.1:8103\n");
        Assert.Equal("full-split", plan.Topology);
        Assert.Equal("pim", plan.Unit);
        Assert.Equal("127.0.0.1:8101", plan.Listen);
        Assert.Equal("/srv/data/pim", plan.Data);
        Assert.Equal("127.0.0.1:8080", plan.Router);
        Assert.Equal(["messaging", "orders"], plan.Peers.Keys);
        Assert.Equal("127.0.0.1:8103", plan.Peers["orders"]);
        Assert.Equal(new Uri("http://127.0.0.1:8102"), plan.PeerUri("messaging"));
        Assert.Throws<TopologyException>(() => plan.PeerUri("pim"));
    }

    [Fact]
    public void Parses_a_plan_without_data()
    {
        var plan = TopologyPlan.Parse("plan 1\ntopology t\nunit orders\nlisten 127.0.0.1:1\nrouter 127.0.0.1:2\n");
        Assert.Null(plan.Data);
        Assert.Empty(plan.Peers);
    }

    [Theory]
    [InlineData("plan 3\n")]
    [InlineData("plan 2\ntopology t\nunit u\nlisten a:1\nrouter a:2\n")]
    [InlineData("plan 2\ntopology t\nunit u\ninstance u@a:1\nlisten a:1\nzone z\ncell c\nrouter a:2\nrenew 1\n")]
    [InlineData("plan 2\ntopology t\nunit u\ninstance u@a:1\nlisten a:1\nzone z\ncell c\nrouter a:2\nregistry a:3\nrenew 01\n")]
    [InlineData("plan 1\ntopology t\nlisten 127.0.0.1:1\n")]
    [InlineData("plan 1\ntopology t\nunit u\nlisten a:1\nrouter a:2\npeer x\n")]
    [InlineData("plan 1\ntopology t\nunit u\nlisten a:1\nrouter a:2\npeer x a:3\npeer x a:4\n")]
    [InlineData("plan 1\ntopology t\nunit u\nlisten a:1\nrouter a:2\nextra\n")]
    public void Refuses_text_that_is_not_a_plan(string text)
    {
        Assert.Throws<TopologyException>(() => TopologyPlan.Parse(text));
    }

    [Fact]
    public void Loads_a_plan_through_the_native_library()
    {
        var manifest = Golden("example.cxt");
        var plan = TopologyPlan.Load(manifest, "pim");
        Assert.Equal("full-split", plan.Topology);
        Assert.Equal("127.0.0.1:8101", plan.Listen);
        Assert.Equal(Path.Combine(Path.GetDirectoryName(manifest)!, "data", "pim"), plan.Data);
        Assert.Equal("127.0.0.1:8102", plan.Peers["messaging"]);
    }

    [Fact]
    public void A_refused_manifest_is_its_located_error()
    {
        var manifest = Golden("bad-duplicate-service.cxt");
        var e = Assert.Throws<TopologyException>(() => TopologyPlan.Load(manifest, "pim"));
        Assert.StartsWith($"{manifest}:8:14: duplicate-service: ", e.Message);
    }

    [Fact]
    public void An_unknown_unit_names_the_units()
    {
        var e = Assert.Throws<TopologyException>(() => TopologyPlan.Load(Golden("example.cxt"), "billing"));
        Assert.Contains("unknown-unit", e.Message);
        Assert.Contains("has no unit billing", e.Message);
    }

    [Fact]
    public void Loads_a_plan_2_for_an_instance_id_through_the_native_library()
    {
        var plan = TopologyPlan.Load(Golden(3, "example.cxt"), "sample@127.0.0.1:8202");
        Assert.Equal(2, plan.Version);
        Assert.Equal("sample", plan.Unit);
        Assert.Equal("sample@127.0.0.1:8202", plan.Instance);
        Assert.Equal("127.0.0.1:8202", plan.Listen);
        Assert.Equal(("west", "c2"), (plan.Zone, plan.Cell));
        Assert.Null(plan.Data);
        Assert.Equal(["127.0.0.1:8761", "127.0.0.1:8762", "127.0.0.1:8763"], plan.RegistryNodes);
        Assert.NotNull(plan.Registry);
        Assert.Equal(TimeSpan.FromSeconds(1), plan.Registry.Renew);
        Assert.Equal(TimeSpan.FromSeconds(3), plan.Registry.Expire);
        Assert.Equal(85, plan.Registry.RenewalThresholdPercent);
        Assert.Equal(TimeSpan.FromMinutes(3), plan.Registry.StaleAfter);
        Assert.Equal(["pim"], plan.Peers.Keys);
        Assert.Equal(["127.0.0.1:8101"], plan.PeerInstances["pim"]);
    }

    [Fact]
    public void Lists_every_instance_of_a_peer_and_keeps_the_first_as_its_address()
    {
        var plan = TopologyPlan.Load(Golden(3, "example.cxt"), "pim");
        Assert.Equal(["127.0.0.1:8201", "127.0.0.1:8202"], plan.PeerInstances["sample"]);
        Assert.Equal("127.0.0.1:8201", plan.Peers["sample"]);
        Assert.Equal("default", plan.Cell);
    }

    [Fact]
    public void A_service_with_several_instances_is_ambiguous()
    {
        var e = Assert.Throws<TopologyException>(() => TopologyPlan.Load(Golden(3, "example.cxt"), "sample"));
        Assert.Contains("ambiguous-unit", e.Message);
    }

    [Fact]
    public void A_plan_1_has_the_defaults_of_plan_2()
    {
        var plan = TopologyPlan.Load(Golden("example.cxt"), "pim");
        Assert.Equal(1, plan.Version);
        Assert.Equal("pim@127.0.0.1:8101", plan.Instance);
        Assert.Empty(plan.RegistryNodes);
        Assert.Null(plan.Registry);
    }
}
