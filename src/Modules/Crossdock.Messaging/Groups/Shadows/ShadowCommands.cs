using Crossdock.Contracts;
using Crossdock.Infrastructure.ChangeLog;
using Crossdock.Messaging.Broker;
using Crossdock.Messaging.Data;
using Crossdock.Messaging.Data.Entities;
using Crossdock.Messaging.Groups.DeadLetters;
using Crossdock.Messaging.Groups.Offsets;
using Crossdock.Messaging.Groups.Replay;
using Crossdock.Messaging.Topics;
using Microsoft.EntityFrameworkCore;

namespace Crossdock.Messaging.Groups.Shadows;

/// <summary>
/// The shadow commands (MSG 6): create, remove, compare and promote. Each validates like any command and returns a typed
/// error for an expected failure. Saves go through the change log, so the caller's scope needs an actor. Internal to the
/// module (no Contracts type, no HTTP).
/// </summary>
internal sealed class ShadowCommands(
    MessagingDbContext db, GroupRegistry registry, GroupCoordinator coordinator, TopicCommands topics, MessageBroker broker, ResultSinks sinks,
    GroupActionAudit actions, DeadLetterAudit deadLetters, PromotionStep promotion, IActorContext actor, IReplayProbe probe, TimeProvider time)
{
    /// <summary>How often a promotion checks whether the live group's leases are done.</summary>

    public async Task<Result<ShadowCreated, ShadowError>> HandleAsync(CreateShadow command, CancellationToken cancellationToken = default)
    {
        if (!GroupNames.IsValid(command.Name))
            return Fail<ShadowCreated>(ShadowErrorCode.InvalidName, $"'{command.Name}' is not a valid group name: use 1 to {GroupNames.MaxLength} characters from a-z, A-Z, 0-9, '.', '_' and '-'.");
        if (command.Settings is { } given && given.Validate() is { Count: > 0 } problems)
            return Fail<ShadowCreated>(ShadowErrorCode.InvalidSettings, string.Join(" ", problems));
        var live = await registry.FindAsync(command.LiveGroup, cancellationToken);
        if (live is null)
            return NotFound<ShadowCreated>(command.LiveGroup);
        if (await db.ShadowGroups.AsNoTracking().AnyAsync(s => s.ShadowGroupId == live.Id, cancellationToken))
            return Fail<ShadowCreated>(ShadowErrorCode.LiveIsAShadow, $"Group '{command.LiveGroup}' is a shadow; a shadow has no shadow.");
        if (await db.ConsumerGroups.AsNoTracking().AnyAsync(g => g.Name == command.Name, cancellationToken))
            return Fail<ShadowCreated>(ShadowErrorCode.GroupExists, $"Group '{command.Name}' already exists.");

        // The start snapshots first (for a group id nothing else knows yet), then the rows in one transaction: a crash
        // between leaves offsets records no group reads.
        var shadowId = BrokerIds.New(time);
        var start = command.StartAt is { } at ? (RewindTo)new RewindTo.Time(at) : new RewindTo.Latest();
        var starts = new List<(GroupSubscriptionInfo Subscription, IReadOnlyList<RewindTarget> Positions)>();
        foreach (var subscription in live.Subscriptions)
            starts.Add((subscription, await coordinator.WriteStartPositionAsync(shadowId, subscription.TopicName, start, cancellationToken)));

        db.ConsumerGroups.Add(new ConsumerGroup { Id = shadowId, Name = command.Name, CreatedAt = time.GetUtcNow().UtcDateTime });
        db.GroupSettings.Add(GroupSettingsRows.From(shadowId, command.Settings ?? live.Settings));
        foreach (var (subscription, positions) in starts)
        {
            db.GroupSubscriptions.Add(new GroupSubscription { GroupId = shadowId, TopicId = subscription.TopicId });
            db.SubscriptionRetryPolicies.Add(RetryPolicyRows.From(shadowId, subscription.TopicId, subscription.Retry));
            actions.StageStartPosition(shadowId, subscription.TopicId, start, positions);
        }

        db.ShadowGroups.Add(new ShadowGroup { ShadowGroupId = shadowId, LiveGroupId = live.Id });
        var liveSink = await ResultSinks.StageAsync(db, topics, live.Id, live.Name, cancellationToken);
        var shadowSink = await ResultSinks.StageAsync(db, topics, shadowId, command.Name, cancellationToken);
        var actionId = actions.StageShadowCreated(live.Id, shadowId);
        try
        {
            await db.SaveChangesAsync(cancellationToken);
        }
        catch (DbUpdateException)
        {
            db.ChangeTracker.Clear();
            if (await db.ConsumerGroups.AsNoTracking().AnyAsync(g => g.Name == command.Name, cancellationToken))
                return Fail<ShadowCreated>(ShadowErrorCode.GroupExists, $"Group '{command.Name}' already exists.");
            throw;
        }

        await coordinator.GroupChangedAsync(live.Id, cancellationToken); // a running live group taps its results from now on
        return Result<ShadowCreated, ShadowError>.Success(new ShadowCreated(actionId, shadowId, command.Name, live.Id, live.Name, liveSink, shadowSink));
    }

    public async Task<Result<ShadowRemoved, ShadowError>> HandleAsync(RemoveShadow command, CancellationToken cancellationToken = default)
    {
        var found = await ShadowAsync(command.Shadow, cancellationToken);
        if (found.IsFailure)
            return Result<ShadowRemoved, ShadowError>.Failure(found.Error);
        var (shadowId, liveId) = found.Value;
        if (coordinator.HasLiveMembers(shadowId))
            return Fail<ShadowRemoved>(ShadowErrorCode.HasMembers, $"Shadow '{command.Shadow}' has live members; they must leave before it can be removed.");

        var others = await db.ShadowGroups.AsNoTracking().Where(s => s.LiveGroupId == liveId && s.ShadowGroupId != shadowId).AnyAsync(cancellationToken);
        var dlqs = await db.DeadLetterQueues.Where(q => q.GroupId == shadowId).ToListAsync(cancellationToken);
        var sinkRows = await db.ResultSinks.Where(s => s.GroupId == shadowId).ToListAsync(cancellationToken);
        if (!others)
            sinkRows.AddRange(await db.ResultSinks.Where(s => s.GroupId == liveId).ToListAsync(cancellationToken));
        var topicIds = dlqs.Select(q => q.DlqTopicId).Concat(sinkRows.Select(s => s.TopicId)).ToList();
        var open = new List<TopicLog>();
        foreach (var topicId in topicIds)
        {
            var name = await db.Topics.AsNoTracking().Where(t => t.Id == topicId).Select(t => t.Name).SingleAsync(cancellationToken);
            if (await broker.GetTopicAsync(name, cancellationToken) is { } log)
                open.Add(log);
        }

        var actionId = actions.StageShadowRemoved(liveId, shadowId);
        await deadLetters.StageDeleteGroupAsync(shadowId, cancellationToken);
        await actions.StageDeleteGroupAsync(shadowId, cancellationToken);
        db.DeadLetterQueues.RemoveRange(dlqs);
        db.ResultSinks.RemoveRange(sinkRows);
        foreach (var topicId in topicIds)
            await topics.StageDeleteAsync(topicId, cancellationToken);
        db.ShadowGroups.RemoveRange(await db.ShadowGroups.Where(s => s.ShadowGroupId == shadowId).ToListAsync(cancellationToken));
        db.SubscriptionRetryPolicies.RemoveRange(await db.SubscriptionRetryPolicies.Where(p => p.GroupId == shadowId).ToListAsync(cancellationToken));
        db.GroupStaticMembers.RemoveRange(await db.GroupStaticMembers.Where(m => m.GroupId == shadowId).ToListAsync(cancellationToken));
        db.GroupSubscriptions.RemoveRange(await db.GroupSubscriptions.Where(s => s.GroupId == shadowId).ToListAsync(cancellationToken));
        db.GroupSettings.RemoveRange(await db.GroupSettings.Where(s => s.GroupId == shadowId).ToListAsync(cancellationToken));
        db.ConsumerGroups.RemoveRange(await db.ConsumerGroups.Where(g => g.Id == shadowId).ToListAsync(cancellationToken));
        await db.SaveChangesAsync(cancellationToken);

        foreach (var log in open)
            broker.Remove(log);
        await coordinator.ForgetAsync(shadowId, cancellationToken);
        await coordinator.GroupChangedAsync(liveId, cancellationToken);
        return Result<ShadowRemoved, ShadowError>.Success(new ShadowRemoved(actionId, shadowId, command.Shadow, liveId));
    }

    public async Task<Result<ShadowCompared, ShadowError>> HandleAsync(CompareShadow command, CancellationToken cancellationToken = default)
    {
        var ignored = command.IgnoredHeaders ?? [];
        if (ignored.Count > ShadowLimits.MaxIgnoredHeaders || ignored.Any(h => string.IsNullOrEmpty(h) || h.Length > ShadowLimits.MaxHeaderNameLength))
        {
            return Fail<ShadowCompared>(
                ShadowErrorCode.InvalidIgnoredHeaders,
                $"Ignore at most {ShadowLimits.MaxIgnoredHeaders} header names, each 1 to {ShadowLimits.MaxHeaderNameLength} characters.");
        }

        var found = await ShadowAsync(command.Shadow, cancellationToken);
        if (found.IsFailure)
            return Result<ShadowCompared, ShadowError>.Failure(found.Error);
        var (shadowId, liveId) = found.Value;
        var liveSink = await sinks.FindAsync(liveId, cancellationToken);
        var shadowSink = await sinks.FindAsync(shadowId, cancellationToken);
        var report = ShadowComparison.Compare(
            liveSink is null ? [] : ResultSinks.Read(liveSink), shadowSink is null ? [] : ResultSinks.Read(shadowSink), [.. ignored]);
        var actionId = await actions.ShadowComparedAsync(liveId, shadowId, report, [.. ignored], cancellationToken);
        return Result<ShadowCompared, ShadowError>.Success(new ShadowCompared(actionId, shadowId, liveId, report));
    }

    /// <summary>
    /// Promotes the shadow: drains the live group, appends the switch (the live group's progress copied to the shadow's id,
    /// the old keys tombstoned) with the promotion's marker in one record batch, runs the database step, then tombstones the
    /// marker. A crash before the batch leaves everything as it was; after it, the coordinator finishes the step at startup.
    /// </summary>
    public async Task<Result<ShadowPromoted, ShadowError>> HandleAsync(PromoteShadow command, CancellationToken cancellationToken = default)
    {
        var who = actor.Actor ?? throw new InvalidOperationException("A promotion needs an actor.");
        if (command.DrainTimeout < TimeSpan.Zero)
            return Fail<ShadowPromoted>(ShadowErrorCode.InvalidDrainTimeout, "A drain timeout cannot be negative.");
        var found = await ShadowAsync(command.Shadow, cancellationToken);
        if (found.IsFailure)
            return Result<ShadowPromoted, ShadowError>.Failure(found.Error);
        var (shadowId, liveId) = found.Value;
        if (await db.ShadowGroups.AsNoTracking().AnyAsync(s => s.LiveGroupId == liveId && s.ShadowGroupId != shadowId, cancellationToken))
            return Fail<ShadowPromoted>(ShadowErrorCode.OtherShadows, "The live group has another shadow; remove it before promoting this one.");
        var live = await registry.FindAsync(liveId, cancellationToken) ?? throw new InvalidOperationException($"Live group {liveId} is gone.");
        var timeout = command.DrainTimeout ?? TimeSpan.FromMilliseconds(live.Settings.VisibilityTimeoutMs);

        using var promoting = coordinator.BeginPromotion(liveId, shadowId);
        var offsets = coordinator.Offsets;
        await offsets.EnsureLoadedAsync(cancellationToken);

        // Drain, then close: the live members get nothing new and finish what they hold, until the timeout.
        var started = time.GetUtcNow();
        var revoked = 0;
        if (coordinator.Find(liveId) is { } liveRuntime)
        {
            liveRuntime.BeginDrain();
            await WaitForDrainAsync(liveRuntime, timeout, cancellationToken);
            var (count, writes) = liveRuntime.Close();
            revoked = count;
            await liveRuntime.WriteInOrderAsync(writes, cancellationToken);
            if (liveRuntime.HasPendingDeadLetters)
                await liveRuntime.PumpDeadLettersAsync(cancellationToken);
        }

        coordinator.Find(shadowId)?.Close();
        var drained = time.GetUtcNow() - started;
        await probe.ReachedAsync(IReplayProbe.PromotionDrained, cancellationToken);

        // The switch: one record batch.
        var marker = new PromotionMarker(BrokerIds.New(time), who, time.GetUtcNow().ToUnixTimeMilliseconds(), shadowId, liveId, (long)timeout.TotalMilliseconds, revoked);
        var batch = new List<OffsetWrite>();
        var copied = new HashSet<OffsetKey>();
        foreach (var key in offsets.KeysOf(liveId))
        {
            var target = key with { GroupId = shadowId };
            copied.Add(target);
            batch.Add(new OffsetWrite(target, offsets.Get(key), offsets.VersionOf(target) + 1));
            batch.Add(new OffsetWrite(key, null, offsets.VersionOf(key) + 1));
        }

        foreach (var stale in offsets.KeysOf(shadowId).Where(k => !copied.Contains(k)))
            batch.Add(new OffsetWrite(stale, null, offsets.VersionOf(stale) + 1));
        batch.Add(OffsetWrite.ForMarker(marker.Key, ReplayMarkers.Encode(marker), offsets.VersionOf(marker.Key) + 1));
        await offsets.WriteAtomicallyAsync(batch, cancellationToken);
        await probe.ReachedAsync(IReplayProbe.PromotionSwitched, cancellationToken);

        await promotion.CommitAsync(marker, cancellationToken);
        await probe.ReachedAsync(IReplayProbe.PromotionCommitted, cancellationToken);
        await offsets.WriteAtomicallyAsync([OffsetWrite.ForMarker(marker.Key, null, offsets.VersionOf(marker.Key) + 1)], cancellationToken);
        return Result<ShadowPromoted, ShadowError>.Success(new ShadowPromoted(marker.ActionId, shadowId, live.Name, liveId, drained, revoked));
    }

    /// <summary>The shadow's id and its live group's id, or why the name is not a shadow.</summary>
    /// <summary>
    /// Waits until the live group holds no lease or the drain timeout passes, whichever comes first. The timeout is a timer
    /// on the broker's <see cref="TimeProvider"/>; the end of the leases is a signal from the group, so nothing polls.
    /// </summary>
    private async Task WaitForDrainAsync(GroupRuntime live, TimeSpan timeout, CancellationToken cancellationToken)
    {
        var noLeases = live.WhenNoLeasesAsync();
        if (noLeases.IsCompleted || timeout <= TimeSpan.Zero)
            return;
        using var stop = CancellationTokenSource.CreateLinkedTokenSource(cancellationToken);
        var timedOut = Task.Delay(timeout, time, stop.Token);
        await Task.WhenAny(noLeases, timedOut);
        await stop.CancelAsync();
        cancellationToken.ThrowIfCancellationRequested();
    }

    private async Task<Result<(Guid Shadow, Guid Live), ShadowError>> ShadowAsync(string name, CancellationToken cancellationToken)
    {
        var shadowId = await db.ConsumerGroups.AsNoTracking().Where(g => g.Name == name).Select(g => (Guid?)g.Id).SingleOrDefaultAsync(cancellationToken);
        if (shadowId is not { } id)
            return Result<(Guid, Guid), ShadowError>.Failure(new ShadowError(ShadowErrorCode.GroupNotFound, $"No group is named '{name}'."));
        var liveId = await db.ShadowGroups.AsNoTracking().Where(s => s.ShadowGroupId == id).Select(s => (Guid?)s.LiveGroupId).SingleOrDefaultAsync(cancellationToken);
        return liveId is { } live
            ? Result<(Guid, Guid), ShadowError>.Success((id, live))
            : Result<(Guid, Guid), ShadowError>.Failure(new ShadowError(ShadowErrorCode.NotAShadow, $"Group '{name}' is not a shadow."));
    }

    private static Result<T, ShadowError> Fail<T>(ShadowErrorCode code, string message) where T : notnull => Result<T, ShadowError>.Failure(new ShadowError(code, message));

    private static Result<T, ShadowError> NotFound<T>(string name) where T : notnull => Fail<T>(ShadowErrorCode.GroupNotFound, $"No group is named '{name}'.");
}
