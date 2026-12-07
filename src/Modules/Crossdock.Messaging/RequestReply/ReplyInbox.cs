using Crossdock.Messaging.Broker;
using Crossdock.Messaging.Topics;

namespace Crossdock.Messaging.RequestReply;

/// <summary>A reply as its caller receives it: what it says, its value, and the responder that sent it.</summary>
internal sealed record ReplyRecord(ReplyStatus Status, byte[]? Value, string? RepliedBy);

/// <summary>The name of an inbox's hidden topic: <c>__rpc.inbox.&lt;inbox id&gt;</c> (the id in "D" format).</summary>
internal static class InboxNames
{
    public const string Prefix = TopicNames.ReservedPrefix + "rpc.inbox.";

    public static string Topic(Guid inboxId) => Prefix + inboxId.ToString("D");
}

/// <summary>
/// A reply inbox as the broker runs it (MSG 8): the hidden topic its replies are appended to, the requester instance that
/// owns it (null while nobody is attached: after a restart, until an instance with its id attaches or it expires), the
/// reader of that owner, and the time of its last heartbeat. Only the owner reads it: replies are read through
/// <see cref="RequestReplyBroker"/>, under <see cref="ReadLock"/>, and handed to the owner's waiting callers.
/// </summary>
internal sealed class ReplyInbox(Guid id, string instanceId, TopicLog topic, long heartbeatMs)
{
    public Guid Id => id;

    public string InstanceId => instanceId;

    public TopicLog Topic => topic;

    /// <summary>Where the owner has read to (one partition). Read and moved under <see cref="ReadLock"/>.</summary>
    public TopicReader Reader { get; } = new(topic, HashRange.Full);

    public Lock ReadLock { get; } = new();

    public RequesterInstance? Owner { get; set; }

    /// <summary>The last heartbeat of an orphan inbox (after a restart); an owned inbox uses its owner's.</summary>
    public long OrphanHeartbeatMs { get; set; } = heartbeatMs;

    private int _appending;
    private TaskCompletionSource? _idle;
    private bool _closing;

    /// <summary>True once the inbox was deleted (it expired): nothing is read or appended any more.</summary>
    public bool Deleted { get; set; }

    /// <summary>True once the inbox is being deleted: no reply may start an append any more.</summary>
    public bool Closing
    {
        get
        {
            lock (ReadLock)
                return _closing;
        }
    }

    /// <summary>
    /// Starts an append of a reply: false once the inbox is closing or deleted (the reply is then recorded as late,
    /// INBOX_EXPIRED). Each true is matched by one <see cref="EndAppend"/>.
    /// </summary>
    public bool TryBeginAppend()
    {
        lock (ReadLock)
        {
            if (_closing || Deleted)
                return false;
            _appending++;
            return true;
        }
    }

    /// <summary>Ends an append started by <see cref="TryBeginAppend"/>.</summary>
    public void EndAppend()
    {
        TaskCompletionSource? idle = null;
        lock (ReadLock)
        {
            if (--_appending == 0 && _idle is not null)
                (idle, _idle) = (_idle, null);
        }

        idle?.TrySetResult();
    }

    /// <summary>
    /// Closes the inbox to new appends and completes when every append already started has ended, so the final read of a
    /// deleted inbox sees every reply that was appended to it.
    /// </summary>
    public Task CloseAsync()
    {
        lock (ReadLock)
        {
            _closing = true;
            if (_appending == 0)
                return Task.CompletedTask;
            _idle ??= new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
            return _idle.Task;
        }
    }
}
