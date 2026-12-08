namespace Crossdock.Eventing.Inbox;

/// <summary>An event handler of the module (<c>{prefix}inbox_handlers</c>): the inbox key's first half.</summary>
public sealed class InboxHandler
{
    /// <summary>A UUIDv7.</summary>
    public Guid Id { get; set; }

    /// <summary>The handler's name (<c>IEventHandler.HandlerName</c>), unique in the module.</summary>
    public string Name { get; set; } = "";
}

/// <summary>
/// An event a handler has handled (<c>{prefix}inbox_messages</c>), written in the same transaction as the handler's changes:
/// any later delivery of the same message is skipped. Where each copy of it was delivered from is in
/// <see cref="InboxMessagePosition"/>; the pruner deletes the message once none of those positions can be delivered again.
/// </summary>
public sealed class InboxMessage
{
    public Guid HandlerId { get; set; }

    /// <summary>The event's message id (its outbox row id).</summary>
    public Guid MessageId { get; set; }

    /// <summary>When the handler's transaction committed it (UTC).</summary>
    public DateTime HandledAt { get; set; }
}

/// <summary>
/// A queue position a copy of a handled message was delivered from (<c>{prefix}inbox_message_positions</c>). A message can be
/// delivered from more than one position: the outbox publishes it again after a crash between the broker's ack and the
/// row's delete (another offset, or another partition after a split), and a redrive delivers it from the dead-letter queue.
/// Each copy's position is recorded when it is handled or skipped, in the same transaction, before the ack. A position
/// holds one record, so it names one message: (handler, partition, offset) is the key.
/// </summary>
public sealed class InboxMessagePosition
{
    public Guid HandlerId { get; set; }

    /// <summary>The partition the copy came from (the handler's queue's, or its dead-letter queue's for a redrive).</summary>
    public Guid QueuePartitionId { get; set; }

    /// <summary>The copy's offset in that partition.</summary>
    public long QueueOffset { get; set; }

    /// <summary>The message the copy is (with <see cref="HandlerId"/>, a foreign key to its <see cref="InboxMessage"/>).</summary>
    public Guid MessageId { get; set; }
}
