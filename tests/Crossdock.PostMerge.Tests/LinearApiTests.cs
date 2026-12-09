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

    private const string Child = """
        {"id":"ID","identifier":"JAM-ID","title":"DB perf: regression in a on c","url":"https://l/ID","state":{"type":"canceled"},
         "labels":{"nodes":[{"name":"Performance"}]},"comments":{"nodes":[{"body":"b"}],"pageInfo":{"hasNextPage":false}}}
        """;

    [Fact]
    public async Task ListChildren_filters_by_title_prefix_and_follows_pages()
    {
        var handler = new FakeHandler(request => Body(request).Contains("\"after\":null")
            ? Json("""{"data":{"issue":{"children":{"nodes":[""" + Child.Replace("ID", "1") + """],"pageInfo":{"hasNextPage":true,"endCursor":"c1"}}}}}""")
            : Json("""{"data":{"issue":{"children":{"nodes":[""" + Child.Replace("ID", "2") + """],"pageInfo":{"hasNextPage":false,"endCursor":null}}}}}"""));

        var tickets = await Api(handler).ListChildrenAsync("JAM-725", "DB perf: ", CancellationToken.None);

        Assert.Equal(["JAM-1", "JAM-2"], tickets.Select(t => t.Identifier));
        Assert.True(tickets[0].Closed);
        Assert.Equal(["Performance"], tickets[0].Labels);
        Assert.Equal(["b"], tickets[0].CommentBodies);
        var first = JsonNode.Parse(handler.Bodies[0])!;
        Assert.Contains("startsWith: $prefix", first["query"]!.GetValue<string>());
        Assert.Equal("DB perf: ", first["variables"]!["prefix"]!.GetValue<string>());
        Assert.Equal("JAM-725", first["variables"]!["id"]!.GetValue<string>());
        Assert.Equal("c1", JsonNode.Parse(handler.Bodies[1])!["variables"]!["after"]!.GetValue<string>());
    }

    [Fact]
    public async Task A_ticket_with_more_comments_than_one_page_stops_the_triage()
    {
        var child = Child.Replace("ID", "1").Replace("\"hasNextPage\":false", "\"hasNextPage\":true");
        var handler = new FakeHandler(_ => Json("""{"data":{"issue":{"children":{"nodes":[""" + child + """],"pageInfo":{"hasNextPage":false}}}}}"""));
        await Assert.ThrowsAsync<InvalidOperationException>(() => Api(handler).ListChildrenAsync("JAM-725", "x", CancellationToken.None));
    }

    [Fact]
    public async Task LabelIds_needs_exactly_one_label_per_name()
    {
        var one = new FakeHandler(_ => Json("""{"data":{"issueLabels":{"nodes":[{"id":"l1","name":"Performance"}]}}}"""));
        Assert.Equal(["l1"], await Api(one).LabelIdsAsync(["Performance"], CancellationToken.None));
        var none = new FakeHandler(_ => Json("""{"data":{"issueLabels":{"nodes":[]}}}"""));
        await Assert.ThrowsAsync<InvalidOperationException>(() => Api(none).LabelIdsAsync(["Performance"], CancellationToken.None));
    }

    [Fact]
    public async Task CreateIssue_sends_team_project_parent_and_labels_then_relate_sends_related()
    {
        var handler = new FakeHandler(request => Body(request).Contains("issueCreate")
            ? Json("""{"data":{"issueCreate":{"success":true,"issue":""" + Child.Replace("ID", "9") + """}}}""")
            : Json("""{"data":{"issueRelationCreate":{"success":true}}}"""));
        var api = Api(handler);

        var ticket = await api.CreateIssueAsync(new LinearParent("p", "JAM-725", "t", "pr"), "title", "body", ["l1", "l2"], CancellationToken.None);
        await api.RelateAsync(ticket.Id, "old", CancellationToken.None);

        Assert.Equal("JAM-9", ticket.Identifier);
        var input = JsonNode.Parse(handler.Bodies[0])!["variables"]!["input"]!;
        Assert.Equal(("t", "pr", "p", "title", "body"), (input["teamId"]!.GetValue<string>(), input["projectId"]!.GetValue<string>(),
            input["parentId"]!.GetValue<string>(), input["title"]!.GetValue<string>(), input["description"]!.GetValue<string>()));
        Assert.Equal(["l1", "l2"], input["labelIds"]!.AsArray().Select(l => l!.GetValue<string>()));
        var relation = JsonNode.Parse(handler.Bodies[1])!["variables"]!["input"]!;
        Assert.Equal(("9", "old", "related"), (relation["issueId"]!.GetValue<string>(), relation["relatedIssueId"]!.GetValue<string>(), relation["type"]!.GetValue<string>()));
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
