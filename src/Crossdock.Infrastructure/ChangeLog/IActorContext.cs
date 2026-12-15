namespace Crossdock.Infrastructure.ChangeLog;

/// <summary>Who is making the current changes, and the correlation ID that groups them.</summary>
public interface IActorContext
{
    /// <summary>Null when nobody has been set. Saving changes without an actor is a programming error.</summary>
    string? Actor { get; }

    string CorrelationId { get; }
}

/// <summary>Scoped, settable actor context. Each DI scope starts with no actor and a fresh correlation ID.</summary>
public sealed class ActorContext : IActorContext
{
    public string? Actor { get; private set; }

    public string CorrelationId { get; private set; } = Guid.CreateVersion7().ToString("D");

    public void Set(string actor, string? correlationId = null)
    {
        ArgumentException.ThrowIfNullOrWhiteSpace(actor);
        Actor = actor;
        if (correlationId is not null)
        {
            ArgumentException.ThrowIfNullOrWhiteSpace(correlationId);
            CorrelationId = correlationId;
        }
    }

    /// <summary>
    /// Continues a correlation that started elsewhere, keeping the actor: what an incoming call with a correlation ID
    /// and no actor sets (ARCH 8, decision 13).
    /// </summary>
    public void SetCorrelationId(string correlationId)
    {
        ArgumentException.ThrowIfNullOrWhiteSpace(correlationId);
        CorrelationId = correlationId;
    }
}

/// <summary>Actor names used by the system itself.</summary>
public static class SystemActors
{
    /// <summary>Work done while the app starts, before it serves requests.</summary>
    public const string Startup = "system:startup";
}
