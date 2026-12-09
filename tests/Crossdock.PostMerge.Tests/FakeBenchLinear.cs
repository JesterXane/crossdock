using Crossdock.PostMerge.Linear;

namespace Crossdock.PostMerge.Tests;

/// <summary>An in-memory Linear for bench-triage and nightly-failure.</summary>
internal sealed class FakeLinear : IBenchLinear
{
    public List<LinearTicket> Tickets { get; } = [];
    public List<(string, string)> Relations { get; } = [];
    public List<string> Uploads { get; } = [];
    public List<string> CreatedLabels { get; private set; } = [];
    public int Reads { get; private set; }

    public void Add(string identifier, string title, string state, IReadOnlyList<string> labels, IReadOnlyList<string> comments) =>
        Tickets.Add(new LinearTicket(identifier, identifier, title, $"https://linear.app/x/{identifier}", state, labels, comments));

    public Task<LinearParent> GetParentAsync(string identifier, CancellationToken ct)
    {
        Assert.Equal(BenchTriage.Parent, identifier);
        return Task.FromResult(new LinearParent("p", identifier, "team", "project"));
    }

    public Task<IReadOnlyList<LinearTicket>> ListChildrenAsync(string parentIdentifier, string titlePrefix, CancellationToken ct)
    {
        Reads++;
        return Task.FromResult<IReadOnlyList<LinearTicket>>(Tickets.Where(t => t.Title.StartsWith(titlePrefix, StringComparison.Ordinal)).ToList());
    }

    public Task<IReadOnlyList<string>> LabelIdsAsync(IReadOnlyList<string> names, CancellationToken ct) =>
        Task.FromResult<IReadOnlyList<string>>(names.ToList());

    public Task<LinearTicket> CreateIssueAsync(LinearParent parent, string title, string description, IReadOnlyList<string> labelIds, CancellationToken ct)
    {
        CreatedLabels = labelIds.ToList();
        var id = $"JAM-{1000 + Tickets.Count(t => t.Identifier.StartsWith("JAM-1", StringComparison.Ordinal) && t.Identifier.Length == 8)}";
        var ticket = new LinearTicket(id, id, title, "u", "backlog", labelIds, []);
        Tickets.Add(ticket);
        return Task.FromResult(ticket);
    }

    public Task RelateAsync(string issueId, string relatedIssueId, CancellationToken ct)
    {
        Relations.Add((issueId, relatedIssueId));
        return Task.CompletedTask;
    }

    public Task CreateCommentAsync(string issueId, string body, CancellationToken ct)
    {
        var i = Tickets.FindIndex(t => t.Id == issueId);
        Tickets[i] = Tickets[i] with { CommentBodies = [.. Tickets[i].CommentBodies, body] };
        return Task.CompletedTask;
    }

    public Task UploadAttachmentAsync(string issueId, string title, string fileName, string contentType, byte[] content, CancellationToken ct)
    {
        Assert.Equal("image/png", contentType);
        Assert.Equal(0x89, content[0]);
        Uploads.Add(title);
        return Task.CompletedTask;
    }
}
