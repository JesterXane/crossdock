using System.Data.Common;

namespace Crossdock.Infrastructure.CrossDb;

/// <summary>
/// One CrossDB error code: its stable name (the Problem Details "code"), its SQLSTATE, whether retrying may succeed,
/// and what it means. Every code is listed in <see cref="CrossDbCodes.All"/>, generated from <c>crossdb/errors.txt</c>
/// (DB 11, JAM-738).
/// </summary>
public sealed record CrossDbCode(string Name, string SqlState, bool IsTransient, string Meaning)
{
    /// <summary>The SQLSTATE class: its first two characters.</summary>
    public string SqlStateClass => SqlState[..2];
}

/// <summary>
/// An error raised by CrossDB. <see cref="Code"/> is the stable name, <see cref="DbException.SqlState"/> the SQLSTATE,
/// and <see cref="DbException.IsTransient"/> says whether retrying may succeed. The concrete type is chosen by the
/// SQLSTATE class (for example <see cref="CrossDbSerializationException"/> for class 40); use <see cref="Create"/>.
/// </summary>
public class CrossDbException : DbException
{
    /// <summary>Creates the exception for a code. Codes are matched by name; an unknown name becomes
    /// <see cref="CrossDbCodes.InternalError"/> with the unknown name kept in the message, so a newer engine's code
    /// never breaks an older client.</summary>
    public static CrossDbException Create(string code, string message, string? traceId = null, Exception? inner = null)
    {
        if (CrossDbCodes.All.TryGetValue(code, out var known))
        {
            return CrossDbCodes.ForClass(known, message, traceId, inner);
        }

        var fallback = CrossDbCodes.All[CrossDbCodes.InternalError];
        return CrossDbCodes.ForClass(fallback, $"unknown CrossDB code '{code}': {message}", traceId, inner);
    }

    /// <summary>Use <see cref="Create"/>; the constructor is for the generated subclasses.</summary>
    protected internal CrossDbException(CrossDbCode code, string message, string? traceId, Exception? inner)
        : base(message, inner)
    {
        CodeInfo = code;
        TraceId = traceId;
    }

    /// <summary>The stable name, for example <c>UniqueViolation</c>.</summary>
    public string Code => CodeInfo.Name;

    /// <summary>The code's full registry entry.</summary>
    public CrossDbCode CodeInfo { get; }

    /// <summary>The W3C trace id of the operation that failed, when the engine had one.</summary>
    public string? TraceId { get; }

    /// <inheritdoc />
    public override string SqlState => CodeInfo.SqlState;

    /// <inheritdoc />
    public override bool IsTransient => CodeInfo.IsTransient;
}
