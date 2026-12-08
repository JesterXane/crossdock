using System.Text.RegularExpressions;

namespace Crossdock.PostMerge;

/// <summary>
/// Makes the relative links of a proof document work outside the repo. A proof embeds its media with paths relative to
/// docs/proof/ (for example <c>![Tests](media/JAM-158/tests.svg)</c>): GitHub resolves them, but in the Linear document
/// they resolve against linear.app and return 404.
/// </summary>
/// <remarks>
/// <list type="bullet">
/// <item>An image becomes <c>{repo}/raw/{merge sha}/docs/proof/…</c>. The raw URL serves the real file of a Git LFS
/// pointer, and the merge commit pins it, so the link keeps working after later changes.</item>
/// <item>An embedded SVG becomes its PNG sibling (the recorder writes a last-frame PNG next to every SVG) when that file
/// exists: GitHub serves raw SVG files as text, which Linear does not show as an image.</item>
/// <item>Any other relative link becomes <c>{repo}/blob/{merge sha}/docs/proof/…</c>.</item>
/// </list>
/// Absolute URLs, in-page anchors and site-absolute paths are left as they are, so rewriting twice changes nothing.
/// A target may be written in angle brackets, <c>[text](&lt;url&gt;)</c> (CommonMark's bracketed link destination). Linear
/// stores every link that way, so the brackets are stripped before the target is judged, and kept around the result.
/// Autolinks (<c>&lt;url&gt;</c>) and bare URLs are not links of the form <c>[text](target)</c>, so they are never matched.
/// </remarks>
public static partial class ProofLinks
{
    public const string ProofDirectory = "docs/proof";

    // ![alt](target "title") or [text](target "title"). The target is either <in angle brackets> (no '>' or newline inside)
    // or bare, with no spaces or parentheses.
    [GeneratedRegex("""(?<bang>!?)\[(?<text>[^\]\n]*)\]\((?:<(?<bracketed>[^>\n]*)>|(?<target>[^)\s]+))(?<title>\s+"[^"\n]*")?\)""")]
    private static partial Regex Link();

    [GeneratedRegex("^[a-zA-Z][a-zA-Z0-9+.-]*:")]
    private static partial Regex Scheme();

    /// <summary>
    /// Rewrites the relative links of <paramref name="markdown"/>. <paramref name="repoFileExists"/> answers whether a
    /// repo-relative path (such as docs/proof/media/JAM-158/tests.png) exists in the merged commit.
    /// </summary>
    public static string Absolutize(string markdown, MergeContext merge, Func<string, bool> repoFileExists) =>
        Link().Replace(markdown, match =>
        {
            var bracketed = match.Groups["bracketed"].Success;
            var target = bracketed ? match.Groups["bracketed"].Value : match.Groups["target"].Value;
            if (!IsRelative(target))
                return match.Value;

            var isImage = match.Groups["bang"].Value == "!";
            var path = RepoPath(target);
            if (isImage && path.EndsWith(".svg", StringComparison.OrdinalIgnoreCase))
            {
                var png = path[..^4] + ".png";
                if (repoFileExists(png))
                    path = png;
            }

            var url = $"{merge.RepoUrl}/{(isImage ? "raw" : "blob")}/{merge.MergeSha}/{path}";
            if (bracketed)
                url = $"<{url}>";
            return $"{match.Groups["bang"].Value}[{match.Groups["text"].Value}]({url}{match.Groups["title"].Value})";
        });

    private static bool IsRelative(string target) =>
        !target.StartsWith('#') && !target.StartsWith('/') && !Scheme().IsMatch(target);

    /// <summary>The repo-relative path of a link target written relative to docs/proof/ ("./" and "../" resolved).</summary>
    private static string RepoPath(string target)
    {
        var parts = new List<string>(ProofDirectory.Split('/'));
        foreach (var part in target.Split('/'))
        {
            if (part is "" or ".")
                continue;
            if (part == "..")
            {
                if (parts.Count > 0)
                    parts.RemoveAt(parts.Count - 1);
                continue;
            }

            parts.Add(part);
        }

        return string.Join('/', parts);
    }
}
