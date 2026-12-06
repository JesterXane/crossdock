using Crossdock.PostMerge.Linear;

namespace Crossdock.PostMerge.Tests;

public class WrapUpTests
{
    private static readonly MergeContext Merge = MergedSectionTests.Merge;

    private static readonly ProofDocument Proof = ProofDocument.Parse(
        "---\nticket: JAM-46\ntitle: T\nsummary: S\n---\n\n# Proof of done: JAM-46\n\n## Summary\n\nText.\n");

    private static readonly LinearState[] States =
    [
        new("s-progress", "In Progress", "started"),
        new("s-review", "In Review", "started"),
        new("s-done", "Done", "completed"),
    ];

    [Fact]
    public async Task Runs_every_step_and_moves_to_Done_last()
    {
        var linear = new FakeLinear(new LinearIssue("i1", "JAM-46", States,
            [new("d1", "Proof of done: JAM-46", "# Proof of done: JAM-46\n\n## Summary\n")],
            [new("a-old", "Proof of done: JAM-46.md (file)"), new("a-other", "PR #2")],
            []));

        await new WrapUp(linear, TextWriter.Null).RunAsync(Merge, Proof, CancellationToken.None);

        Assert.Equal(["update d1", "upload Proof of done: JAM-46.md (file)", "delete a-old", "comment", "state s-done"], linear.Calls);
        Assert.Contains("## Merged", linear.LastDocumentContent);
        Assert.Contains(WrapUp.CommentMarker(Merge), linear.LastComment);
    }

    [Fact]
    public async Task Creates_the_document_when_missing()
    {
        var linear = new FakeLinear(new LinearIssue("i1", "JAM-46", States, [], [], []));

        await new WrapUp(linear, TextWriter.Null).RunAsync(Merge, Proof, CancellationToken.None);

        Assert.Equal("create Proof of done: JAM-46", linear.Calls[0]);
        Assert.StartsWith("# Proof of done: JAM-46", linear.LastDocumentContent);
        Assert.DoesNotContain("ticket: JAM-46", linear.LastDocumentContent);
    }

    [Fact]
    public async Task The_Linear_document_embeds_media_by_absolute_url_when_created_or_updated()
    {
        var proof = ProofDocument.Parse(
            "---\nticket: JAM-46\ntitle: T\nsummary: S\n---\n\n# Proof of done: JAM-46\n\n## Visual demo\n\n![Demo](media/JAM-46/demo.svg)\n");
        var expected = "![Demo](https://github.com/JesterXane/crossdock/raw/0123456789abcdef/docs/proof/media/JAM-46/demo.png)";
        bool Exists(string path) => path == "docs/proof/media/JAM-46/demo.png";

        var created = new FakeLinear(new LinearIssue("i1", "JAM-46", States, [], [], []));
        await new WrapUp(created, TextWriter.Null, Exists).RunAsync(Merge, proof, CancellationToken.None);

        Assert.Equal("create Proof of done: JAM-46", created.Calls[0]);
        Assert.Contains(expected, created.LastDocumentContent);
        Assert.DoesNotContain("](media/", created.LastDocumentContent);

        // The agent's copy of the proof in Linear has the same relative links: they are fixed on update too.
        var updated = new FakeLinear(new LinearIssue("i1", "JAM-46", States,
            [new("d1", "Proof of done: JAM-46", "# Proof of done: JAM-46\n\n## Visual demo\n\n![Demo](media/JAM-46/demo.svg)\n")], [], []));
        await new WrapUp(updated, TextWriter.Null, Exists).RunAsync(Merge, proof, CancellationToken.None);

        Assert.Equal("update d1", updated.Calls[0]);
        Assert.Contains(expected, updated.LastDocumentContent);
        Assert.Contains("## Merged", updated.LastDocumentContent);
    }

    [Fact]
    public async Task Rerun_does_not_post_a_second_comment()
    {
        var linear = new FakeLinear(new LinearIssue("i1", "JAM-46", States, [], [],
            [$"{WrapUp.CommentMarker(Merge)} (PR #2)"]));

        await new WrapUp(linear, TextWriter.Null).RunAsync(Merge, Proof, CancellationToken.None);

        Assert.DoesNotContain("comment", linear.Calls);
        Assert.Equal("state s-done", linear.Calls[^1]);
    }

    [Fact]
    public async Task A_failed_step_leaves_the_ticket_out_of_Done()
    {
        var linear = new FakeLinear(new LinearIssue("i1", "JAM-46", States, [], [], [])) { FailUpload = true };

        await Assert.ThrowsAsync<InvalidOperationException>(
            () => new WrapUp(linear, TextWriter.Null).RunAsync(Merge, Proof, CancellationToken.None));

        Assert.DoesNotContain(linear.Calls, c => c.StartsWith("state"));
    }

    [Fact]
    public async Task Fails_before_any_change_when_the_team_has_no_Done_state()
    {
        var linear = new FakeLinear(new LinearIssue("i1", "JAM-46", [States[0]], [], [], []));

        await Assert.ThrowsAsync<InvalidOperationException>(
            () => new WrapUp(linear, TextWriter.Null).RunAsync(Merge, Proof, CancellationToken.None));

        Assert.Empty(linear.Calls);
    }

    [Fact]
    public async Task Check_makes_no_changes()
    {
        var linear = new FakeLinear(new LinearIssue("i1", "JAM-46", States, [], [], []));

        var (_, done) = await new WrapUp(linear, TextWriter.Null).CheckAsync("JAM-46", CancellationToken.None);

        Assert.Equal("s-done", done.Id);
        Assert.Empty(linear.Calls);
    }

    private sealed class FakeLinear(LinearIssue issue) : ILinearApi
    {
        public List<string> Calls { get; } = [];
        public string LastDocumentContent { get; private set; } = "";
        public string LastComment { get; private set; } = "";
        public bool FailUpload { get; init; }

        public Task<LinearIssue> GetIssueAsync(string identifier, CancellationToken ct) => Task.FromResult(issue);

        public Task CreateDocumentAsync(string issueId, string title, string content, CancellationToken ct)
        {
            Calls.Add($"create {title}");
            LastDocumentContent = content;
            return Task.CompletedTask;
        }

        public Task UpdateDocumentAsync(string documentId, string content, CancellationToken ct)
        {
            Calls.Add($"update {documentId}");
            LastDocumentContent = content;
            return Task.CompletedTask;
        }

        public Task DeleteAttachmentAsync(string attachmentId, CancellationToken ct)
        {
            Calls.Add($"delete {attachmentId}");
            return Task.CompletedTask;
        }

        public Task UploadAttachmentAsync(string issueId, string title, string fileName, string contentType, byte[] content, CancellationToken ct)
        {
            if (FailUpload)
                throw new InvalidOperationException("upload failed");
            Calls.Add($"upload {title}");
            return Task.CompletedTask;
        }

        public Task CreateCommentAsync(string issueId, string body, CancellationToken ct)
        {
            Calls.Add("comment");
            LastComment = body;
            return Task.CompletedTask;
        }

        public Task SetStateAsync(string issueId, string stateId, CancellationToken ct)
        {
            Calls.Add($"state {stateId}");
            return Task.CompletedTask;
        }
    }
}
