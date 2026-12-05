using System.Net;
using System.Text;
using System.Text.Json.Nodes;
using Crossdock.PostMerge.Linear;

namespace Crossdock.PostMerge.Tests;

/// <summary>Runs LinearApi against recorded response shapes, so JSON parsing and HTTP details are covered.</summary>
public class LinearApiTests
{
    [Fact]
    public async Task GetIssue_parses_connections()
    {
        var handler = new FakeHandler(_ => Json("""
            {"data":{"issue":{"id":"i1","identifier":"JAM-46",
              "team":{"states":{"nodes":[{"id":"s1","name":"Done","type":"completed"}]}},
              "documents":{"nodes":[{"id":"d1","title":"Proof of done: JAM-46","content":"# x"}]},
              "attachments":{"nodes":[{"id":"a1","title":"t"}]},
              "comments":{"nodes":[{"body":"hello"}]}}}}
            """));

        var issue = await Api(handler).GetIssueAsync("JAM-46", CancellationToken.None);

        Assert.Equal("i1", issue.Id);
        Assert.Equal("Done", Assert.Single(issue.States).Name);
        Assert.Equal("# x", Assert.Single(issue.Documents).Content);
        Assert.Equal("a1", Assert.Single(issue.Attachments).Id);
        Assert.Equal("hello", Assert.Single(issue.CommentBodies));
        Assert.Equal("key", handler.Requests[0].Headers.GetValues("Authorization").Single());
    }

    [Fact]
    public async Task UploadAttachment_puts_bytes_with_the_signed_headers_then_creates_the_attachment()
    {
        var handler = new FakeHandler(request => request.Method == HttpMethod.Put
            ? new HttpResponseMessage(HttpStatusCode.OK)
            : Body(request).Contains("fileUpload")
                ? Json("""
                    {"data":{"fileUpload":{"success":true,"uploadFile":{
                      "uploadUrl":"https://storage.example/upload","assetUrl":"https://uploads.linear.app/asset",
                      "headers":[{"key":"x-goog-content-length-range","value":"3,3"},
                                 {"key":"Content-Disposition","value":"attachment; filename=\"JAM-46.md\""}]}}}}
                    """)
                : Json("""{"data":{"attachmentCreate":{"success":true}}}"""));

        await Api(handler).UploadAttachmentAsync("i1", "Proof of done: JAM-46.md (file)", "JAM-46.md", "text/markdown", "abc"u8.ToArray(), CancellationToken.None);

        var put = handler.Requests.Single(r => r.Method == HttpMethod.Put);
        Assert.Equal("https://storage.example/upload", put.RequestUri!.ToString());
        Assert.Equal("3,3", put.Headers.GetValues("x-goog-content-length-range").Single());
        Assert.Equal("text/markdown", put.Content!.Headers.ContentType!.MediaType);
        Assert.Contains("JAM-46.md", put.Content.Headers.ContentDisposition!.ToString());
        Assert.False(put.Headers.Contains("Authorization"));

        var create = JsonNode.Parse(handler.Bodies[^1])!["variables"]!["input"]!;
        Assert.Equal("https://uploads.linear.app/asset", create["url"]!.GetValue<string>());
        Assert.Equal("i1", create["issueId"]!.GetValue<string>());
    }

    [Fact]
    public async Task Failed_upload_does_not_create_an_attachment()
    {
        var handler = new FakeHandler(request => request.Method == HttpMethod.Put
            ? new HttpResponseMessage(HttpStatusCode.Forbidden)
            : Json("""{"data":{"fileUpload":{"success":true,"uploadFile":{"uploadUrl":"https://s/u","assetUrl":"https://a","headers":[]}}}}"""));

        await Assert.ThrowsAsync<InvalidOperationException>(() =>
            Api(handler).UploadAttachmentAsync("i1", "t", "f.md", "text/markdown", [1], CancellationToken.None));

        Assert.DoesNotContain(handler.Bodies, b => b.Contains("attachmentCreate"));
    }

    [Fact]
    public async Task GraphQL_errors_throw() =>
        await Assert.ThrowsAsync<InvalidOperationException>(() =>
            Api(new FakeHandler(_ => Json("""{"errors":[{"message":"Authentication required"}]}""")))
                .GetIssueAsync("JAM-46", CancellationToken.None));

    [Fact]
    public async Task Unsuccessful_mutation_throws() =>
        await Assert.ThrowsAsync<InvalidOperationException>(() =>
            Api(new FakeHandler(_ => Json("""{"data":{"issueUpdate":{"success":false}}}""")))
                .SetStateAsync("i1", "s1", CancellationToken.None));

    private static LinearApi Api(FakeHandler handler) => new(new HttpClient(handler), "key");

    private static HttpResponseMessage Json(string json) =>
        new(HttpStatusCode.OK) { Content = new StringContent(json, Encoding.UTF8, "application/json") };

    private static string Body(HttpRequestMessage request) => request.Content!.ReadAsStringAsync().Result;

    private sealed class FakeHandler(Func<HttpRequestMessage, HttpResponseMessage> respond) : HttpMessageHandler
    {
        public List<HttpRequestMessage> Requests { get; } = [];
        public List<string> Bodies { get; } = [];

        protected override async Task<HttpResponseMessage> SendAsync(HttpRequestMessage request, CancellationToken ct)
        {
            Requests.Add(request);
            if (request.Content is not null && request.Method == HttpMethod.Post)
                Bodies.Add(await request.Content.ReadAsStringAsync(ct));
            return respond(request);
        }
    }
}
