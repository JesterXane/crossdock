namespace Crossdock.PostMerge.Tests;

public sealed class WikiPublisherTests : IDisposable
{
    private readonly string _root = Directory.CreateTempSubdirectory("postmerge-").FullName;
    private readonly string _repo;
    private readonly string _wiki;

    public WikiPublisherTests()
    {
        _repo = Directory.CreateDirectory(Path.Combine(_root, "repo", "docs", "wiki")).Parent!.Parent!.FullName;
        _wiki = Directory.CreateDirectory(Path.Combine(_root, "wiki")).FullName;
    }

    public void Dispose() => Directory.Delete(_root, recursive: true);

    private void Source(string name, string content) => File.WriteAllText(Path.Combine(_repo, "docs", "wiki", name), content);

    private string Wiki(string name) => File.ReadAllText(Path.Combine(_wiki, name));

    [Fact]
    public void Adds_and_updates_pages_and_writes_the_Progress_Log()
    {
        File.WriteAllText(Path.Combine(_wiki, "Home.md"), "old");
        Source("Home.md", "new home");
        Source("Architecture.md", "arch");

        var written = WikiPublisher.Publish(_repo, _wiki, "log");

        Assert.Equal("new home", Wiki("Home.md"));
        Assert.Equal("arch", Wiki("Architecture.md"));
        Assert.Equal("log", Wiki("Progress-Log.md"));
        Assert.Equal(3, written.Count);
    }

    [Fact]
    public void Never_deletes_pages_that_exist_only_on_the_wiki()
    {
        File.WriteAllText(Path.Combine(_wiki, "Hand-Made.md"), "keep me");
        Source("Home.md", "home");

        WikiPublisher.Publish(_repo, _wiki, "log");

        Assert.Equal("keep me", Wiki("Hand-Made.md"));
    }

    [Fact]
    public void Rejects_a_hand_written_Progress_Log_in_the_source()
    {
        Source("Progress-Log.md", "manual");

        Assert.Throws<InvalidOperationException>(() => WikiPublisher.Publish(_repo, _wiki, "log"));
    }
}
