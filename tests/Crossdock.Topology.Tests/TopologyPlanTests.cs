using Crossdock.Topology;

namespace Crossdock.Topology.Tests;

public sealed class TopologyPlanTests
{
    private static string Golden(string name)
    {
        var dir = new DirectoryInfo(AppContext.BaseDirectory);
        while (dir is not null && !File.Exists(Path.Combine(dir.FullName, "Crossdock.slnx")))
        {
            dir = dir.Parent;
        }
        Assert.NotNull(dir);
        return Path.Combine(dir.FullName, "arch", "crates", "arch-topology", "golden", "topology", "v1", name);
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
    [InlineData("plan 2\n")]
    [InlineData("plan 1\ntopology t\nlisten 127.0.0.1:1\n")]
    [InlineData("plan 1\ntopology t\nunit u\nlisten a:1\nrouter a:2\npeer x\n")]
    [InlineData("plan 1\ntopology t\nunit u\nlisten a:1\nrouter a:2\npeer x a:3\npeer x a:4\n")]
    [InlineData("plan 1\ntopology t\nunit u\nlisten a:1\nrouter a:2\nextra\n")]
    public void Refuses_text_that_is_not_plan_1(string text)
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
}
