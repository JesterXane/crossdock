namespace Crossdock.PostMerge.Linear;

/// <summary>An issue's team and project, which new sub-issues take.</summary>
public sealed record LinearParent(string Id, string Identifier, string TeamId, string? ProjectId);

/// <summary>A bench-triage ticket: its workflow state type (backlog, unstarted, started, completed, canceled, ...),
/// labels and comment bodies.</summary>
public sealed record LinearTicket(
    string Id,
    string Identifier,
    string Title,
    string Url,
    string StateType,
    IReadOnlyList<string> Labels,
    IReadOnlyList<string> CommentBodies)
{
    public bool Closed => StateType is "completed" or "canceled" or "duplicate";
}

/// <summary>The Linear operations bench-triage needs (DB 9, JAM-736, decisions 12, 38-40). Each shape is checked
/// against Linear's published schema (packages/sdk/src/schema.graphql in github.com/linear/linear).</summary>
public interface IBenchLinear
{
    Task<LinearParent> GetParentAsync(string identifier, CancellationToken ct);

    /// <summary>The direct sub-issues of <paramref name="parentIdentifier"/> whose titles start with
    /// <paramref name="titlePrefix"/>, archived ones included.</summary>
    Task<IReadOnlyList<LinearTicket>> ListChildrenAsync(string parentIdentifier, string titlePrefix, CancellationToken ct);

    /// <summary>The IDs of the labels named <paramref name="names"/>; throws when one is missing.</summary>
    Task<IReadOnlyList<string>> LabelIdsAsync(IReadOnlyList<string> names, CancellationToken ct);

    Task<LinearTicket> CreateIssueAsync(LinearParent parent, string title, string description, IReadOnlyList<string> labelIds, CancellationToken ct);

    Task RelateAsync(string issueId, string relatedIssueId, CancellationToken ct);

    Task CreateCommentAsync(string issueId, string body, CancellationToken ct);

    Task UploadAttachmentAsync(string issueId, string title, string fileName, string contentType, byte[] content, CancellationToken ct);
}
