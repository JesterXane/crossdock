using System.Text;
using Microsoft.AspNetCore.Http;

namespace Crossdock.Rpc;

/// <summary>
/// The JSON debug mode's problem details (RFC 9457) and the binding's HTTP refusals, in the chassis's canonical form
/// (wiki ARCH-Chassis-HTTP-Format, "Problem details"): <c>type</c>, <c>title</c>, <c>status</c>, <c>detail</c> (if
/// any), <c>code</c>, then any extension member. The codes, statuses and titles are the chassis's (decisions 45 and
/// 46; Rust's <c>arch_chassis::problem</c>), so a C# service answers as a Rust one does.
/// </summary>
public static class RpcProblems
{
    /// <summary>The base of every problem type URI.</summary>
    public const string TypeBase = "https://github.com/JesterXane/crossdock/wiki/Problem-Types#";

    public const string ContentType = "application/problem+json";

    private static readonly Dictionary<string, (int Status, string Title)> Types = new()
    {
        ["rpc-contract-error"] = (422, "Contract error"),
        ["rpc-cancelled"] = (400, "The call was cancelled"),
        ["rpc-unknown"] = (500, "The call failed with an unknown error"),
        ["rpc-invalid-argument"] = (400, "The request is not valid"),
        ["rpc-deadline-exceeded"] = (504, "The deadline passed"),
        ["rpc-not-found"] = (404, "Not found"),
        ["rpc-already-exists"] = (409, "Already exists"),
        ["rpc-permission-denied"] = (403, "Permission denied"),
        ["rpc-resource-exhausted"] = (413, "A resource is exhausted"),
        ["rpc-failed-precondition"] = (400, "A precondition failed"),
        ["rpc-aborted"] = (409, "The call was aborted"),
        ["rpc-out-of-range"] = (400, "Out of range"),
        ["rpc-unimplemented"] = (404, "The method is not implemented"),
        ["rpc-internal"] = (500, "The service failed"),
        ["rpc-unavailable"] = (503, "The service is unavailable"),
        ["rpc-data-loss"] = (500, "Data was lost"),
        ["rpc-unauthenticated"] = (401, "Not authenticated"),
        ["chassis-method-not-allowed"] = (405, "The method is not allowed for this path"),
        ["chassis-unsupported-media-type"] = (415, "The request content type is not supported"),
        ["chassis-version-not-supported"] = (505, "The HTTP version is not supported"),
    };

    /// <summary>The problem JSON of type <paramref name="code"/>, and its HTTP status.</summary>
    public static (int Status, string Json) Render(string code, string? detail, JsonValue? error = null)
    {
        var (status, title) = Types[code];
        var members = new List<KeyValuePair<string, JsonValue>>
        {
            new("type", JsonValue.Str(TypeBase + code)),
            new("title", JsonValue.Str(title)),
            new("status", JsonValue.Number((long)status)),
        };
        if (detail is not null)
        {
            members.Add(new("detail", JsonValue.Str(detail)));
        }

        members.Add(new("code", JsonValue.Str(code)));
        if (error is not null)
        {
            members.Add(new("error", error));
        }

        return (status, JsonValue.Object(members).ToText());
    }

    /// <summary>The problem of a failed call: its <c>rpc-&lt;status&gt;</c> type; a code outside 1 to 16 is named in the detail.</summary>
    public static (int Status, string Json) Failed(RpcException f)
    {
        var code = StatusText.ProblemCode(f.Status);
        var s = (uint)f.Status;
        var detail = s is >= 1 and <= 16 ? f.Detail : $"status {s}: {f.Detail}";
        return Render(code, detail);
    }

    /// <summary>The problem of a contract error: <c>rpc-contract-error</c> with the error's JSON as <c>error</c>.</summary>
    public static (int Status, string Json) Contract(JsonValue error) => Render("rpc-contract-error", null, error);

    /// <summary>The problem of a request the binding refuses: 405, 415 or 505.</summary>
    public static (int Status, string Json) Refused(int status, string detail) => Render(
        status switch
        {
            405 => "chassis-method-not-allowed",
            415 => "chassis-unsupported-media-type",
            505 => "chassis-version-not-supported",
            _ => throw new ArgumentOutOfRangeException(nameof(status)),
        },
        detail);

    /// <summary>Writes a problem as the response.</summary>
    public static async Task WriteAsync(HttpResponse response, (int Status, string Json) problem)
    {
        response.StatusCode = problem.Status;
        response.ContentType = ContentType;
        if (problem.Status == 405)
        {
            response.Headers.Allow = "POST";
        }

        await response.Body.WriteAsync(Encoding.UTF8.GetBytes(problem.Json)).ConfigureAwait(false);
    }
}
