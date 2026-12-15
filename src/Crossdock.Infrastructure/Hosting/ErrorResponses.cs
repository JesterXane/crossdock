using System.Diagnostics;

using Microsoft.AspNetCore.Builder;
using Microsoft.AspNetCore.Http;
using Microsoft.Extensions.DependencyInjection;

namespace Crossdock.Infrastructure.Hosting;

/// <summary>
/// Makes every error response from any module RFC 9457 Problem Details with a "code" extension and a "traceId".
/// Modules set their own codes; anything without one gets a generic code from its status. Responses never carry
/// exception messages or stack traces.
/// </summary>
public static class ErrorResponses
{
    public const string InternalError = "InternalError";
    public const string RouteNotFound = "RouteNotFound";

    public static IServiceCollection AddErrorResponses(this IServiceCollection services) =>
        services.AddProblemDetails(options => options.CustomizeProblemDetails = context =>
        {
            var problem = context.ProblemDetails;
            var status = problem.Status ?? context.HttpContext.Response.StatusCode;

            problem.Extensions.TryAdd("code", CodeFor(status));
            problem.Extensions["traceId"] = Activity.Current?.Id ?? context.HttpContext.TraceIdentifier;

            if (status >= StatusCodes.Status500InternalServerError)
            {
                // Never leak internals: drop anything the framework or a handler attached about the exception.
                problem.Detail = null;
                problem.Extensions.Remove("exception");
                problem.Extensions.Remove("errors");
            }
        });

    /// <summary>Unhandled exceptions become a 500 InternalError; responses with an empty body (an unmatched route) become Problem Details.</summary>
    public static WebApplication UseErrorResponses(this WebApplication app)
    {
        app.UseExceptionHandler();
        app.UseStatusCodePages();
        return app;
    }

    private static string CodeFor(int status) => status switch
    {
        StatusCodes.Status400BadRequest => "BadRequest",
        StatusCodes.Status401Unauthorized => "Unauthorized",
        StatusCodes.Status403Forbidden => "Forbidden",
        StatusCodes.Status404NotFound => RouteNotFound,
        StatusCodes.Status405MethodNotAllowed => "MethodNotAllowed",
        StatusCodes.Status415UnsupportedMediaType => "UnsupportedMediaType",
        >= StatusCodes.Status500InternalServerError => InternalError,
        _ => "HttpError",
    };
}
