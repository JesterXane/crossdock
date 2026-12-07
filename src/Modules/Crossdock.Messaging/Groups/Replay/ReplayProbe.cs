namespace Crossdock.Messaging.Groups.Replay;

/// <summary>
/// Named points of a rewind and of a promotion, between their durable steps. The app's probe does nothing; the kill tests
/// register one that reports the point and stops the process there, so a crash at each step can be tested.
/// </summary>
internal interface IReplayProbe
{
    /// <summary>The rewind is decided; nothing is written yet.</summary>
    public const string RewindDecided = "rewind-decided";

    /// <summary>The rewind's snapshots and its marker are in <c>__consumer_offsets</c>; the audit is not written yet.</summary>
    public const string RewindWritten = "rewind-written";

    /// <summary>The rewind's audit is written; its marker is not tombstoned yet.</summary>
    public const string RewindAudited = "rewind-audited";

    /// <summary>The live group is drained (or its leases revoked); the switch is not written yet.</summary>
    public const string PromotionDrained = "promotion-drained";

    /// <summary>The switch and its marker are in <c>__consumer_offsets</c>; the database step is not done yet.</summary>
    public const string PromotionSwitched = "promotion-switched";

    /// <summary>The database step is committed; the marker is not tombstoned yet.</summary>
    public const string PromotionCommitted = "promotion-committed";

    Task ReachedAsync(string point, CancellationToken cancellationToken = default);
}

/// <summary>The app's probe: does nothing.</summary>
internal sealed class NoReplayProbe : IReplayProbe
{
    public Task ReachedAsync(string point, CancellationToken cancellationToken = default) => Task.CompletedTask;
}
