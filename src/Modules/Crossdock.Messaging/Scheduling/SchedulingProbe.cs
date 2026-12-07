namespace Crossdock.Messaging.Scheduling;

/// <summary>
/// Named points of a release and of a cancel, between their durable steps. The app's probe does nothing; the kill tests
/// register one that reports the point and stops the process there, so a crash at each step can be tested.
/// </summary>
internal interface ISchedulingProbe
{
    /// <summary>The release intents are in the delay log; nothing is published yet.</summary>
    public const string ReleaseIntended = "release-intended";

    /// <summary>
    /// Before each publish to an exchange (a queue or an exchange target) in a release batch: the batch's topic targets may
    /// already be published.
    /// </summary>
    public const string ReleaseExchangePublishing = "release-exchange-publishing";

    /// <summary>The batch is published to its targets (with the release marker); the tombstones are not written yet.</summary>
    public const string ReleasePublished = "release-published";

    /// <summary>The cancel tombstone is in the delay log; the audit row is not written yet.</summary>
    public const string CancelWritten = "cancel-written";

    Task ReachedAsync(string point, CancellationToken cancellationToken = default);
}

/// <summary>The app's probe: does nothing.</summary>
internal sealed class NoSchedulingProbe : ISchedulingProbe
{
    public Task ReachedAsync(string point, CancellationToken cancellationToken = default) => Task.CompletedTask;
}
