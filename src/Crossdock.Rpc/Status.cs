using System.Text;

namespace Crossdock.Rpc;

/// <summary>
/// A gRPC status code (gRPC's statuscodes.md): 0 to 16. Codes outside that range are kept by number, as a cast.
/// </summary>
public enum RpcStatus : uint
{
    Ok = 0,
    Cancelled = 1,
    Unknown = 2,
    InvalidArgument = 3,
    DeadlineExceeded = 4,
    NotFound = 5,
    AlreadyExists = 6,
    PermissionDenied = 7,
    ResourceExhausted = 8,
    FailedPrecondition = 9,
    Aborted = 10,
    OutOfRange = 11,
    Unimplemented = 12,
    Internal = 13,
    Unavailable = 14,
    DataLoss = 15,
    Unauthenticated = 16,
}

/// <summary>
/// A call that ended with a transport status (decision 51): what the generated client throws for every method form,
/// and what a handler throws to end its call with a status. Contract errors are <c>Result&lt;T, E&gt;</c>, never this.
/// </summary>
public sealed class RpcException(RpcStatus status, string message) : Exception(StatusText.Describe(status, message))
{
    public RpcStatus Status { get; } = status;

    /// <summary>The status message, as <c>grpc-message</c> carries it.</summary>
    public string Detail { get; } = message;

    /// <summary>
    /// The retry pushback (rpc/1 revision 1.2, <c>grpc-retry-pushback-ms</c>): null when absent, a wait in
    /// milliseconds when 0 or more, and "do not retry" when negative. A handler sets it on the exception it throws;
    /// the client sets it from the trailer it received. Only the resilience pipeline acts on it.
    /// </summary>
    public int? PushbackMs { get; init; }
}

/// <summary>
/// The retry pushback field (wiki ARCH-RPC-Format, "Retry pushback"; gRPC's A6, "Pushback"); a port of Rust's
/// <c>arch_wire::RetryPushback</c>.
/// </summary>
public static class RetryPushback
{
    public const string Field = "grpc-retry-pushback-ms";

    /// <summary>
    /// What a client reads from the field's value: the wait, or -1 ("do not retry") for a negative value or one that
    /// is not a signed 32-bit decimal with no unnecessary leading zeros, as A6 reads it.
    /// </summary>
    public static int Read(string value)
    {
        var digits = value.StartsWith('-') ? value[1..] : value;
        var wellFormed = digits.Length > 0 && digits.All(char.IsAsciiDigit) && !(digits.Length > 1 && digits[0] == '0')
            && !(value.StartsWith('-') && digits == "0");
        return wellFormed
            && int.TryParse(value, System.Globalization.NumberStyles.AllowLeadingSign, System.Globalization.CultureInfo.InvariantCulture, out var v)
            && v >= 0
                ? v
                : -1;
    }

    /// <summary>The value a server writes: the milliseconds, or <c>-1</c> for "do not retry".</summary>
    public static string Write(int pushbackMs) =>
        pushbackMs < 0 ? "-1" : pushbackMs.ToString(System.Globalization.CultureInfo.InvariantCulture);
}

/// <summary>The names and mappings of gRPC statuses (wiki ARCH-RPC-Format, "Status codes"); a port of <c>arch-rpc</c>'s.</summary>
public static class StatusText
{
    private static readonly string[] Names =
    [
        "OK", "CANCELLED", "UNKNOWN", "INVALID_ARGUMENT", "DEADLINE_EXCEEDED", "NOT_FOUND", "ALREADY_EXISTS",
        "PERMISSION_DENIED", "RESOURCE_EXHAUSTED", "FAILED_PRECONDITION", "ABORTED", "OUT_OF_RANGE", "UNIMPLEMENTED",
        "INTERNAL", "UNAVAILABLE", "DATA_LOSS", "UNAUTHENTICATED",
    ];

    /// <summary>The code's name in statuscodes.md, or null outside 0 to 16.</summary>
    public static string? Name(RpcStatus status) => (uint)status < Names.Length ? Names[(int)status] : null;

    /// <summary><c>4 DEADLINE_EXCEEDED: message</c>.</summary>
    public static string Describe(RpcStatus status, string message) =>
        Name(status) is { } n ? $"{(uint)status} {n}: {message}" : $"{(uint)status}: {message}";

    /// <summary>
    /// The JSON debug mode's problem type code: <c>rpc-</c> and the status name in lowercase with hyphens. A code
    /// outside 1 to 16 is <c>rpc-unknown</c>, as a gRPC client reads an unknown code as UNKNOWN.
    /// </summary>
    public static string ProblemCode(RpcStatus status) =>
        status != RpcStatus.Ok && Name(status) is { } n
            ? "rpc-" + n.ToLowerInvariant().Replace('_', '-')
            : "rpc-unknown";

    /// <summary>
    /// The HTTP status of a failed call in the JSON debug mode (decision 45): the spec's table for the statuses it
    /// lists, and the HTTP mapping of google/rpc/code.proto for the others. A code with no name is 500.
    /// </summary>
    public static int HttpStatus(RpcStatus status) => status switch
    {
        RpcStatus.InvalidArgument or RpcStatus.Cancelled or RpcStatus.FailedPrecondition or RpcStatus.OutOfRange => 400,
        RpcStatus.Unauthenticated => 401,
        RpcStatus.PermissionDenied => 403,
        RpcStatus.Unimplemented or RpcStatus.NotFound => 404,
        RpcStatus.AlreadyExists or RpcStatus.Aborted => 409,
        RpcStatus.ResourceExhausted => 413,
        RpcStatus.Unavailable => 503,
        RpcStatus.DeadlineExceeded => 504,
        _ => 500,
    };

    /// <summary>
    /// The status a client reports when the stream is reset instead of ending with trailers, as gRPC's
    /// PROTOCOL-HTTP2.md maps RST_STREAM codes: CANCEL (0x8) is CANCELLED, REFUSED_STREAM (0x7) is UNAVAILABLE, and
    /// every other code is INTERNAL.
    /// </summary>
    public static RpcStatus ResetStatus(long code) => code switch
    {
        0x8 => RpcStatus.Cancelled,
        0x7 => RpcStatus.Unavailable,
        _ => RpcStatus.Internal,
    };

    /// <summary>
    /// The status a client reports for a response that is not a gRPC response, as gRPC's
    /// http-grpc-status-mapping.md maps its HTTP status.
    /// </summary>
    public static RpcStatus FromHttp(int http) => http switch
    {
        400 => RpcStatus.Internal,
        401 => RpcStatus.Unauthenticated,
        403 => RpcStatus.PermissionDenied,
        404 => RpcStatus.Unimplemented,
        429 or 502 or 503 or 504 => RpcStatus.Unavailable,
        _ => RpcStatus.Unknown,
    };

    /// <summary>
    /// Encodes <c>grpc-message</c> as gRPC's Percent-Encoded production does: the UTF-8 bytes of the text, with every
    /// byte outside 0x20 to 0x7E, and <c>%</c> itself, written as <c>%XX</c> in uppercase hex.
    /// </summary>
    public static string PercentEncode(string text)
    {
        var sb = new StringBuilder(text.Length);
        foreach (var b in Encoding.UTF8.GetBytes(text))
        {
            if (b is >= 0x20 and <= 0x7e && b != (byte)'%')
            {
                sb.Append((char)b);
            }
            else
            {
                sb.Append('%').Append(b.ToString("X2", System.Globalization.CultureInfo.InvariantCulture));
            }
        }

        return sb.ToString();
    }

    /// <summary>
    /// Decodes <c>grpc-message</c>. A <c>%</c> not followed by two hex digits is kept as it is, and invalid UTF-8 is
    /// replaced, as gRPC asks of a receiver, so a bad message never hides the status.
    /// </summary>
    public static string PercentDecode(string text)
    {
        static int Hex(char c) => c switch
        {
            >= '0' and <= '9' => c - '0',
            >= 'a' and <= 'f' => c - 'a' + 10,
            >= 'A' and <= 'F' => c - 'A' + 10,
            _ => -1,
        };

        var bytes = new List<byte>(text.Length);
        for (var i = 0; i < text.Length; i++)
        {
            if (text[i] == '%' && i + 2 < text.Length && Hex(text[i + 1]) is var h and >= 0
                && Hex(text[i + 2]) is var l and >= 0)
            {
                bytes.Add((byte)((h << 4) | l));
                i += 2;
                continue;
            }

            // Header values reach .NET as text; a byte above 0x7E stays one byte (Latin-1), as it arrived.
            bytes.Add(text[i] <= 0xff ? (byte)text[i] : (byte)'?');
        }

        return Encoding.UTF8.GetString(bytes.ToArray());
    }
}
