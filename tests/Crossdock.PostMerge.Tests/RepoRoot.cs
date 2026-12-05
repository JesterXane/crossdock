namespace Crossdock.PostMerge.Tests;

internal static class RepoRoot
{
    public static string Find()
    {
        var dir = new DirectoryInfo(AppContext.BaseDirectory);
        while (dir is not null && !File.Exists(Path.Combine(dir.FullName, "Crossdock.slnx")))
            dir = dir.Parent;
        return dir?.FullName ?? throw new InvalidOperationException("Crossdock.slnx not found.");
    }
}
