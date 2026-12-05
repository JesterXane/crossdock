using System.Diagnostics;

namespace Crossdock.PostMerge;

public sealed record CommitInfo(string Sha, string ShortSha, DateTimeOffset Date, string Subject);

public interface IGitHistory
{
    /// <summary>Commits reachable from the given ref, newest first.</summary>
    IReadOnlyList<CommitInfo> Log(string reference);
}

public sealed class GitHistory(string repoRoot) : IGitHistory
{
    private const char Separator = '\u001f';

    public IReadOnlyList<CommitInfo> Log(string reference)
    {
        var start = new ProcessStartInfo("git")
        {
            WorkingDirectory = repoRoot,
            RedirectStandardOutput = true,
            RedirectStandardError = true,
        };
        foreach (var arg in new[] { "log", "--format=%H%x1f%h%x1f%cI%x1f%s", reference })
            start.ArgumentList.Add(arg);

        using var process = Process.Start(start) ?? throw new InvalidOperationException("Could not start git.");
        var output = process.StandardOutput.ReadToEnd();
        var error = process.StandardError.ReadToEnd();
        process.WaitForExit();
        if (process.ExitCode != 0)
            throw new InvalidOperationException($"git log failed: {error}");

        return output
            .Split('\n', StringSplitOptions.RemoveEmptyEntries)
            .Select(line => line.Split(Separator))
            .Select(p => new CommitInfo(p[0], p[1], DateTimeOffset.Parse(p[2]), p[3]))
            .ToList();
    }
}
