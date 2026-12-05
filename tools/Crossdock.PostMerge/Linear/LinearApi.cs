using System.Net.Http.Headers;
using System.Net.Http.Json;
using System.Text.Json.Nodes;

namespace Crossdock.PostMerge.Linear;

/// <summary>ILinearApi over Linear's GraphQL endpoint, authenticated with a personal API key.</summary>
public sealed class LinearApi(HttpClient http, string apiKey) : ILinearApi
{
    public static readonly Uri Endpoint = new("https://api.linear.app/graphql");

    public async Task<LinearIssue> GetIssueAsync(string identifier, CancellationToken ct)
    {
        const string query = """
            query($id: String!) {
              issue(id: $id) {
                id identifier
                team { states { nodes { id name type } } }
                documents { nodes { id title content } }
                attachments { nodes { id title } }
                comments(first: 250) { nodes { body } }
              }
            }
            """;
        var issue = (await SendAsync(query, new JsonObject { ["id"] = identifier }, ct))["issue"]
            ?? throw new InvalidOperationException($"Linear issue {identifier} not found.");

        return new LinearIssue(
            Id: Str(issue, "id"),
            Identifier: Str(issue, "identifier"),
            States: Nodes(issue["team"]?["states"]).Select(n => new LinearState(Str(n, "id"), Str(n, "name"), Str(n, "type"))).ToList(),
            Documents: Nodes(issue["documents"]).Select(n => new LinearDocument(Str(n, "id"), Str(n, "title"), n["content"]?.GetValue<string>() ?? "")).ToList(),
            Attachments: Nodes(issue["attachments"]).Select(n => new LinearAttachment(Str(n, "id"), Str(n, "title"))).ToList(),
            CommentBodies: Nodes(issue["comments"]).Select(n => Str(n, "body")).ToList());
    }

    public Task CreateDocumentAsync(string issueId, string title, string content, CancellationToken ct) =>
        MutateAsync("documentCreate", "mutation($input: DocumentCreateInput!) { documentCreate(input: $input) { success } }",
            new JsonObject { ["input"] = new JsonObject { ["issueId"] = issueId, ["title"] = title, ["content"] = content } }, ct);

    public Task UpdateDocumentAsync(string documentId, string content, CancellationToken ct) =>
        MutateAsync("documentUpdate", "mutation($id: String!, $input: DocumentUpdateInput!) { documentUpdate(id: $id, input: $input) { success } }",
            new JsonObject { ["id"] = documentId, ["input"] = new JsonObject { ["content"] = content } }, ct);

    public Task DeleteAttachmentAsync(string attachmentId, CancellationToken ct) =>
        MutateAsync("attachmentDelete", "mutation($id: String!) { attachmentDelete(id: $id) { success } }",
            new JsonObject { ["id"] = attachmentId }, ct);

    public async Task UploadAttachmentAsync(string issueId, string title, string fileName, string contentType, byte[] content, CancellationToken ct)
    {
        const string prepare = """
            mutation($contentType: String!, $filename: String!, $size: Int!) {
              fileUpload(contentType: $contentType, filename: $filename, size: $size) {
                success
                uploadFile { uploadUrl assetUrl headers { key value } }
              }
            }
            """;
        var upload = (await SendAsync(prepare,
            new JsonObject { ["contentType"] = contentType, ["filename"] = fileName, ["size"] = content.Length }, ct))["fileUpload"]?["uploadFile"]
            ?? throw new InvalidOperationException("Linear fileUpload returned no upload target.");

        using var put = new HttpRequestMessage(HttpMethod.Put, Str(upload, "uploadUrl")) { Content = new ByteArrayContent(content) };
        put.Content.Headers.ContentType = new MediaTypeHeaderValue(contentType);
        put.Headers.CacheControl = CacheControlHeaderValue.Parse("public, max-age=31536000");
        foreach (var header in Nodes(upload["headers"]))
        {
            var (key, value) = (Str(header, "key"), Str(header, "value"));
            if (!put.Headers.TryAddWithoutValidation(key, value))
                put.Content.Headers.TryAddWithoutValidation(key, value);
        }

        using var response = await http.SendAsync(put, ct);
        if (!response.IsSuccessStatusCode)
            throw new InvalidOperationException($"Upload of {fileName} failed: {(int)response.StatusCode} {await response.Content.ReadAsStringAsync(ct)}");

        await MutateAsync("attachmentCreate", "mutation($input: AttachmentCreateInput!) { attachmentCreate(input: $input) { success } }",
            new JsonObject { ["input"] = new JsonObject { ["issueId"] = issueId, ["title"] = title, ["url"] = Str(upload, "assetUrl") } }, ct);
    }

    public Task CreateCommentAsync(string issueId, string body, CancellationToken ct) =>
        MutateAsync("commentCreate", "mutation($input: CommentCreateInput!) { commentCreate(input: $input) { success } }",
            new JsonObject { ["input"] = new JsonObject { ["issueId"] = issueId, ["body"] = body } }, ct);

    public Task SetStateAsync(string issueId, string stateId, CancellationToken ct) =>
        MutateAsync("issueUpdate", "mutation($id: String!, $input: IssueUpdateInput!) { issueUpdate(id: $id, input: $input) { success } }",
            new JsonObject { ["id"] = issueId, ["input"] = new JsonObject { ["stateId"] = stateId } }, ct);

    private async Task MutateAsync(string field, string mutation, JsonObject variables, CancellationToken ct)
    {
        var data = await SendAsync(mutation, variables, ct);
        if (data[field]?["success"]?.GetValue<bool>() != true)
            throw new InvalidOperationException($"Linear {field} did not succeed.");
    }

    private async Task<JsonNode> SendAsync(string query, JsonObject variables, CancellationToken ct)
    {
        using var request = new HttpRequestMessage(HttpMethod.Post, Endpoint)
        {
            Content = JsonContent.Create(new JsonObject { ["query"] = query, ["variables"] = variables }),
        };
        request.Headers.TryAddWithoutValidation("Authorization", apiKey);

        using var response = await http.SendAsync(request, ct);
        var body = await response.Content.ReadAsStringAsync(ct);
        var json = JsonNode.Parse(body);

        if (!response.IsSuccessStatusCode || json?["errors"] is JsonArray { Count: > 0 })
            throw new InvalidOperationException($"Linear API error ({(int)response.StatusCode}): {body}");

        return json?["data"] ?? throw new InvalidOperationException($"Linear API returned no data: {body}");
    }

    // Accepts a GraphQL connection ({ nodes: [...] }) or a plain list such as fileUpload's headers.
    private static IEnumerable<JsonNode> Nodes(JsonNode? node) => node switch
    {
        JsonArray list => list.OfType<JsonNode>(),
        JsonObject connection => (connection["nodes"] as JsonArray ?? []).OfType<JsonNode>(),
        _ => [],
    };

    private static string Str(JsonNode node, string name) =>
        node[name]?.GetValue<string>() ?? throw new InvalidOperationException($"Linear response is missing '{name}'.");
}
