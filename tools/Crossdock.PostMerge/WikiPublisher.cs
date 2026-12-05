namespace Crossdock.PostMerge;

/// <summary>Writes docs/wiki/*.md and the generated Progress Log into a checked-out wiki repo. Adds and updates only; never deletes.</summary>
public static class WikiPublisher
{
    public static IReadOnlyList<string> Publish(string repoRoot, string wikiDirectory, string progressLog)
    {
        var source = Path.Combine(repoRoot, "docs", "wiki");
        var written = new List<string>();

        foreach (var page in Directory.GetFiles(source, "*.md"))
        {
            var name = Path.GetFileName(page);
            if (Path.GetFileNameWithoutExtension(name) == ProgressLog.PageName)
                throw new InvalidOperationException($"docs/wiki/{name} must not exist: the Progress Log is generated.");

            File.Copy(page, Path.Combine(wikiDirectory, name), overwrite: true);
            written.Add(name);
        }

        var logName = $"{ProgressLog.PageName}.md";
        File.WriteAllText(Path.Combine(wikiDirectory, logName), progressLog);
        written.Add(logName);

        return written;
    }
}
