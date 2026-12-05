namespace Crossdock.PostMerge.Linear;

public sealed record LinearState(string Id, string Name, string Type);

public sealed record LinearDocument(string Id, string Title, string Content);

public sealed record LinearAttachment(string Id, string Title);

public sealed record LinearIssue(
    string Id,
    string Identifier,
    IReadOnlyList<LinearState> States,
    IReadOnlyList<LinearDocument> Documents,
    IReadOnlyList<LinearAttachment> Attachments,
    IReadOnlyList<string> CommentBodies);

/// <summary>The Linear operations the post-merge wrap-up needs.</summary>
public interface ILinearApi
{
    Task<LinearIssue> GetIssueAsync(string identifier, CancellationToken ct);
    Task CreateDocumentAsync(string issueId, string title, string content, CancellationToken ct);
    Task UpdateDocumentAsync(string documentId, string content, CancellationToken ct);
    Task DeleteAttachmentAsync(string attachmentId, CancellationToken ct);
    Task UploadAttachmentAsync(string issueId, string title, string fileName, string contentType, byte[] content, CancellationToken ct);
    Task CreateCommentAsync(string issueId, string body, CancellationToken ct);
    Task SetStateAsync(string issueId, string stateId, CancellationToken ct);
}
