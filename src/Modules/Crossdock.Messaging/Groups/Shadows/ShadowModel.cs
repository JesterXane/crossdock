namespace Crossdock.Messaging.Groups.Shadows;

/// <summary>Limits of the shadow commands.</summary>
internal static class ShadowLimits
{
    /// <summary>The longest header name a comparison's ignore list may hold.</summary>
    public const int MaxHeaderNameLength = 256;

    /// <summary>The most header names a comparison's ignore list may hold.</summary>
    public const int MaxIgnoredHeaders = 100;
}

/// <summary>
/// Creates a shadow of a live group (MSG 6): a new consumer group <paramref name="Name"/>, linked to the live group, that
/// reads the same topics with its own offsets, from the latest offset (or from <paramref name="StartAt"/>), with copies of
/// the live group's subscriptions and retry policies, and the live group's settings unless <paramref name="Settings"/> is
/// given. Both groups get a result sink. Audited under the live group.
/// </summary>
internal sealed record CreateShadow(string LiveGroup, string Name, DateTimeOffset? StartAt = null, ConsumerGroupSettings? Settings = null) : IGroupCommand
{
    string IGroupCommand.Group => LiveGroup;
}

/// <summary>
/// Removes a shadow without promoting it: its rows, link, result sink, its own dead-letter queues and offsets; the live
/// group's sink too when it has no other shadow. Refused while the shadow has live members. Audited under the live group.
/// </summary>
internal sealed record RemoveShadow(string Shadow) : IGroupCommand
{
    string IGroupCommand.Group => Shadow;
}

/// <summary>
/// Compares a shadow's results with its live group's, joined by source position; header names in
/// <paramref name="IgnoredHeaders"/> are left out of the comparison. Audited under the live group.
/// </summary>
internal sealed record CompareShadow(string Shadow, IReadOnlyList<string>? IgnoredHeaders = null) : IGroupCommand
{
    string IGroupCommand.Group => Shadow;
}

/// <summary>
/// Promotes a shadow (MSG 6): it takes over its live group's name, settings, retry policies, static members and dead-letter
/// queues, and continues from the live group's committed offsets and acks, with its parks and open dead letters. The live
/// group is drained first (its members get nothing new and finish or nack what they hold) for at most
/// <paramref name="DrainTimeout"/> (the live group's visibility timeout when null); leases still out then are revoked and
/// delivered again by the promoted group. The switch is atomic in <c>__consumer_offsets</c>; the live definition is retired
/// and the promotion audited under the promoted group. Its members, and the shadow's, must join the promoted group again.
/// </summary>
internal sealed record PromoteShadow(string Shadow, TimeSpan? DrainTimeout = null) : IGroupCommand
{
    string IGroupCommand.Group => Shadow;

    bool IGroupCommand.TouchesLiveGroup => true;
}

internal sealed record ShadowCreated(Guid ActionId, Guid ShadowGroupId, string Name, Guid LiveGroupId, string LiveGroup, string LiveResultTopic, string ShadowResultTopic);

internal sealed record ShadowRemoved(Guid ActionId, Guid ShadowGroupId, string Name, Guid LiveGroupId);

/// <summary>A comparison run: its audit action and the report.</summary>
internal sealed record ShadowCompared(Guid ActionId, Guid ShadowGroupId, Guid LiveGroupId, ShadowReport Report);

/// <summary>
/// A promotion: its audit action, the promoted group (the shadow's id, now with the live group's name), the retired live
/// group, how long the drain took and how many leases it revoked.
/// </summary>
internal sealed record ShadowPromoted(Guid ActionId, Guid GroupId, string Name, Guid RetiredLiveGroupId, TimeSpan Drained, int LeasesRevoked);

internal enum ShadowErrorCode
{
    /// <summary>The shadow's name is not a valid group name.</summary>
    InvalidName,

    /// <summary>The settings are not valid.</summary>
    InvalidSettings,

    /// <summary>No group has that name.</summary>
    GroupNotFound,

    /// <summary>A group with the shadow's name exists already.</summary>
    GroupExists,

    /// <summary>The group named as a shadow is not one.</summary>
    NotAShadow,

    /// <summary>The group named as the live group is itself a shadow (a shadow has no shadow).</summary>
    LiveIsAShadow,

    /// <summary>The shadow has live members (RemoveShadow): they must leave first.</summary>
    HasMembers,

    /// <summary>The live group has another shadow (PromoteShadow): remove it first.</summary>
    OtherShadows,

    /// <summary>An ignored header name is empty, too long, or there are too many.</summary>
    InvalidIgnoredHeaders,

    /// <summary>The drain timeout is negative.</summary>
    InvalidDrainTimeout,
}

/// <summary>An expected failure of a shadow command. Nothing was changed when it is returned.</summary>
internal sealed record ShadowError(ShadowErrorCode Code, string Message);
