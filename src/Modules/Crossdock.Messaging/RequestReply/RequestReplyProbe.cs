namespace Crossdock.Messaging.RequestReply;

/// <summary>
/// Named points of request/reply between its durable steps (MSG 8). The app's probe does nothing; the kill tests register
/// one that reports the point and stops the process there, so a crash at each step can be tested.
/// </summary>
internal interface IRequestReplyProbe
{
    /// <summary>The cancel record is in <c>__rpc.cancels</c> (on disk); its CANCELLED audit row is not written yet.</summary>
    public const string CancelLogged = "cancel-logged";

    /// <summary>A new inbox's topic and row are committed; the request that created it is not published yet.</summary>
    public const string InboxCreated = "inbox-created";

    /// <summary>A reply is appended to an inbox (on disk); its owner has not read it yet.</summary>
    public const string ReplyAppended = "reply-appended";

    /// <summary>An expiring inbox is closed to new replies and its unread ones are recorded; its topic and row are not deleted yet.</summary>
    public const string InboxDrained = "inbox-drained";

    Task ReachedAsync(string point, CancellationToken cancellationToken = default);
}

/// <summary>The app's probe: does nothing.</summary>
internal sealed class NoRequestReplyProbe : IRequestReplyProbe
{
    public Task ReachedAsync(string point, CancellationToken cancellationToken = default) => Task.CompletedTask;
}
