namespace Crossdock.Orm.Demo;

/// <summary>Runs one scene or all of them, in order, and reports whether each behaved.</summary>
internal static class DemoRunner
{
    public static readonly string[] Scenes = ["build", "skip", "error", "run"];

    public static bool Run(string scene, Narrator n)
    {
        var ok = true;
        using var fixture = new BuildFixture();
        var build = new BuildScenes(n, fixture);
        foreach (var s in scene == "all" ? Scenes : [scene])
        {
            ok &= s switch
            {
                "build" => build.Build(),
                "skip" => build.Skip(),
                "error" => build.Error(),
                "run" => new RunScene(n).Run(),
                _ => throw new ArgumentOutOfRangeException(nameof(scene), scene, null),
            };
        }
        return ok;
    }
}
