using Crossdock.Messaging.Demo.Scenarios;
using Crossdock.Messaging.Groups.DeadLetters;

namespace Crossdock.Messaging.Demo;

/// <summary>Runs the chosen scenarios in temporary directories and says whether each showed what it should.</summary>
internal static class DemoRunner
{
    public static bool Run(string scenario, Narrator narrator)
    {
        var ok = true;
        if (scenario is "crash-recovery" or "all")
            ok &= InTemporaryDirectory(directory => Succeeded(new CrashRecoveryScenario(narrator, directory).Run()));
        if (scenario is "compaction" or "all")
            ok &= InTemporaryDirectory(directory => Succeeded(new CompactionScenario(narrator, directory).Run()));
        if (scenario is "hash-ranges" or "partitions" or "all")
            ok &= InTemporaryDirectory(directory => Succeeded(new HashRangesScenario(narrator, directory).RunAsync().GetAwaiter().GetResult()));
        if (scenario is "live-split" or "partitions" or "all")
            ok &= InTemporaryDirectory(directory => Succeeded(new LiveRepartitionScenario(narrator, directory, merge: false).RunAsync().GetAwaiter().GetResult(), expectedActive: 16));
        if (scenario is "merge" or "partitions" or "all")
            ok &= InTemporaryDirectory(directory => Succeeded(new LiveRepartitionScenario(narrator, directory, merge: true).RunAsync().GetAwaiter().GetResult(), expectedActive: 8));
        if (scenario is "per-key-order" or "partitions" or "all")
            ok &= InTemporaryDirectory(directory => Succeeded(new PerKeyOrderScenario(narrator, directory).RunAsync().GetAwaiter().GetResult()));
        if (scenario is "autoscale" or "partitions" or "all")
            ok &= InTemporaryDirectory(directory => Succeeded(new AutoscaleScenario(narrator, directory).RunAsync().GetAwaiter().GetResult()));
        if (scenario is "exchange-types" or "exchanges" or "all")
            ok &= InTemporaryDirectory(directory => Succeeded(new ExchangeTypesScenario(narrator, directory).RunAsync().GetAwaiter().GetResult()));
        if (scenario is "runtime-binding" or "exchanges" or "all")
            ok &= InTemporaryDirectory(directory => Succeeded(new RuntimeBindingScenario(narrator, directory).RunAsync().GetAwaiter().GetResult()));
        if (scenario is "store-once" or "exchanges" or "all")
            ok &= InTemporaryDirectory(directory => Succeeded(new StoreOnceScenario(narrator, directory).RunAsync().GetAwaiter().GetResult()));
        if (scenario is "replay" or "exchanges" or "all")
            ok &= InTemporaryDirectory(directory => Succeeded(new ReplayScenario(narrator, directory).RunAsync().GetAwaiter().GetResult()));
        if (scenario is "unroutable" or "exchanges" or "all")
            ok &= InTemporaryDirectory(directory => Succeeded(new UnroutableScenario(narrator, directory).RunAsync().GetAwaiter().GetResult()));
        if (scenario is "exchange-tree" or "exchanges" or "all")
            ok &= InTemporaryDirectory(directory => Succeeded(new ExchangeTreeScenario(narrator, directory).RunAsync().GetAwaiter().GetResult()));
        if (scenario is "head-of-line" or "groups" or "all")
            ok &= InTemporaryDirectory(directory => Succeeded(new HeadOfLineScenario(narrator, directory).RunAsync().GetAwaiter().GetResult()));
        if (scenario is "member-kill" or "groups" or "all")
            ok &= InTemporaryDirectory(directory => Succeeded(new MemberKillScenario(narrator, directory).RunAsync().GetAwaiter().GetResult()));
        if (scenario is "rebalance" or "groups" or "all")
            ok &= InTemporaryDirectory(directory => Succeeded(new CooperativeRebalanceScenario(narrator, directory).RunAsync().GetAwaiter().GetResult()));
        if (scenario is "split-consume" or "groups" or "all")
            ok &= InTemporaryDirectory(directory => Succeeded(new SplitWhileConsumingScenario(narrator, directory).RunAsync().GetAwaiter().GetResult()));
        if (scenario is "lag-split" or "groups" or "all")
            ok &= InTemporaryDirectory(directory => Succeeded(new LagSplitScenario(narrator, directory).RunAsync().GetAwaiter().GetResult()));
        if (scenario is "poison" or "dead-letters" or "all")
            ok &= InTemporaryDirectory(directory => Succeeded(new PoisonScenario(narrator, directory).RunAsync().GetAwaiter().GetResult()));
        if (scenario is "parked" or "dead-letters" or "all")
            ok &= InTemporaryDirectory(directory => Succeeded(new ParkedScenario(narrator, directory).RunAsync().GetAwaiter().GetResult()));
        if (scenario is "restart" or "dead-letters" or "all")
            ok &= InTemporaryDirectory(directory => Succeeded(new RestartScenario(narrator, directory).RunAsync().GetAwaiter().GetResult()));
        if (scenario is "redrive" or "dead-letters" or "all")
            ok &= InTemporaryDirectory(directory => Succeeded(new RedriveScenario(narrator, directory).RunAsync().GetAwaiter().GetResult()));
        if (scenario is "filters" or "dead-letters" or "all")
            ok &= InTemporaryDirectory(directory => Succeeded(new FiltersScenario(narrator, directory).RunAsync().GetAwaiter().GetResult()));
        if (scenario is "rewind-time" or "reprocessing" or "all")
            ok &= InTemporaryDirectory(directory => Succeeded(new RewindTimeScenario(narrator, directory).RunAsync().GetAwaiter().GetResult()));
        if (scenario is "rewind-split" or "reprocessing" or "all")
            ok &= InTemporaryDirectory(directory => Succeeded(new RewindSplitScenario(narrator, directory).RunAsync().GetAwaiter().GetResult()));
        if (scenario is "start-position" or "reprocessing" or "all")
            ok &= InTemporaryDirectory(directory => Succeeded(new StartPositionScenario(narrator, directory).RunAsync().GetAwaiter().GetResult()));
        if (scenario is "shadow" or "reprocessing" or "all")
            ok &= InTemporaryDirectory(directory => Succeeded(new ShadowScenario(narrator, directory).RunAsync().GetAwaiter().GetResult()));
        if (scenario is "replay-audit" or "reprocessing" or "all")
            ok &= InTemporaryDirectory(directory => Succeeded(new ReplayAuditScenario(narrator, directory).RunAsync().GetAwaiter().GetResult()));
        if (scenario is "schedule" or "scheduling" or "all")
            ok &= InTemporaryDirectory(directory => Succeeded(new ScheduleScenario(narrator, directory).RunAsync().GetAwaiter().GetResult()));
        if (scenario is "cancel" or "scheduling" or "all")
            ok &= InTemporaryDirectory(directory => Succeeded(new CancelScenario(narrator, directory).RunAsync().GetAwaiter().GetResult()));
        if (scenario is "ttl" or "scheduling" or "all")
            ok &= InTemporaryDirectory(directory => Succeeded(new TtlScenario(narrator, directory).RunAsync().GetAwaiter().GetResult()));
        if (scenario is "priority" or "scheduling" or "all")
            ok &= InTemporaryDirectory(directory => Succeeded(new PriorityScenario(narrator, directory).RunAsync().GetAwaiter().GetResult()));
        if (scenario is "rpc" or "request-reply" or "all")
            ok &= InTemporaryDirectory(directory => Succeeded(new RpcScenario(narrator, directory).RunAsync().GetAwaiter().GetResult()));
        if (scenario is "rpc-timeout" or "request-reply" or "all")
            ok &= InTemporaryDirectory(directory => Succeeded(new RpcTimeoutScenario(narrator, directory).RunAsync().GetAwaiter().GetResult()));
        if (scenario is "rpc-cancel" or "request-reply" or "all")
            ok &= InTemporaryDirectory(directory => Succeeded(new RpcCancelScenario(narrator, directory).RunAsync().GetAwaiter().GetResult()));
        if (scenario is "outbox-restart" or "outbox" or "all")
            ok &= InTemporaryDirectory(directory => Succeeded(new OutboxRestartScenario(narrator, directory).RunAsync().GetAwaiter().GetResult()));
        if (scenario is "outbox-duplicate" or "outbox" or "all")
            ok &= InTemporaryDirectory(directory => Succeeded(new OutboxDuplicateScenario(narrator, directory).RunAsync().GetAwaiter().GetResult()));
        if (scenario is "outbox-poison" or "outbox" or "all")
            ok &= InTemporaryDirectory(directory => Succeeded(new OutboxPoisonScenario(narrator, directory).RunAsync().GetAwaiter().GetResult()));
        if (scenario is "outbox-rollback" or "outbox" or "all")
            ok &= InTemporaryDirectory(directory => Succeeded(new OutboxRollbackScenario(narrator, directory).RunAsync().GetAwaiter().GetResult()));

        narrator.Output.WriteLine();
        narrator.Output.Flush();
        return ok;
    }

    /// <summary>The crash-recovery scenario showed recovery working: the tear was truncated and every record read back.</summary>
    public static bool Succeeded(CrashRecoveryOutcome outcome) =>
        !outcome.CleanShutdownAfterKill
        && outcome.TruncatedBytes >= outcome.TornBatchBytes
        && outcome.RecoveredLogEnd > outcome.LastAcknowledgedBeforeKill
        && outcome.EveryRecordMatches
        && outcome.RecordsReadBack == outcome.FinalLogEnd;

    /// <summary>The compaction scenario showed one record per key, then the tombstone gone.</summary>
    public static bool Succeeded(CompactionOutcome outcome) =>
        outcome.AfterCompaction.Records.Select(r => r.Key).Distinct().Count() == outcome.AfterCompaction.Records.Count
        && outcome.AfterCompaction.Records.Any(r => r.Value is null)
        && outcome.AfterTombstoneRetention.Records.All(r => r.Value is not null)
        && outcome.TombstonesRemoved == 1;

    /// <summary>The hash-range scenario showed 8 ranges tiling the space, every partition used and every key in its range.</summary>
    public static bool Succeeded(HashRangesOutcome outcome) =>
        outcome.RangesTile && outcome.EachKeyInItsRange && outcome.MessagesPerPartition.Count == 8 && outcome.MessagesPerPartition.All(c => c > 0);

    /// <summary>A live split or merge ended with the expected partitions, tiling, and nothing lost, duplicated or out of order.</summary>
    public static bool Succeeded(LiveRepartitionOutcome outcome, int expectedActive) =>
        outcome.ActiveAfter == expectedActive && outcome.RangesTile && outcome.Acknowledged > 0 && outcome.Read == outcome.Acknowledged
        && outcome is { OutOfOrder: 0, Lost: 0, Duplicated: 0 };

    /// <summary>The per-key order scenario read every message back, in order per key.</summary>
    public static bool Succeeded(PerKeyOrderOutcome outcome) =>
        outcome.Read == outcome.Messages && outcome is { OutOfOrder: 0, Lost: 0, Duplicated: 0 };

    /// <summary>
    /// The auto-scaler scenario showed every rule: a sustained split near the weighted median (not the middle), a cooldown
    /// decline then a re-split once it ended, a hot-key decline, a 4-way split at 4x, no change with auto-scaling off, and
    /// merges after 10 quiet minutes.
    /// </summary>
    public static bool Succeeded(AutoscaleOutcome o) =>
        o.SplitAtSecond - o.AboveSinceSecond >= 60
        && o.SplitPoint is > 0x3000_0000_0000_0000UL and < 0x6000_0000_0000_0000UL
        && o.SplitShares.Count == 2 && o.SplitShares.All(s => s >= 0.30)
        && o.CooldownDeclined && o.CooldownRemainingSeconds > 0
        && o.ResplitAtSecond >= o.SplitAtSecond + 300 && o.OrdersActiveAfterCooldown == 4
        && o.HotKeyDeclined && o.HotKeyShare >= 0.25 && o.EventsActive == 1
        && o.NWays == 4 && o.NWayLoadRatio >= 4
        && o.AuditDecisions == 0 && o.AuditActive == 1 && o.AuditLoadRatio >= 4
        && o.Merges == 2 && o.MergeAtSecond > 0 && o.ReturnsActive == 2;

    /// <summary>Every message reached exactly its expected queues, the hash split follows the weights, and keys are sticky.</summary>
    public static bool Succeeded(ExchangeTypesOutcome o) =>
        o.Mismatches == 0 && o.SameKeySameQueue && o.HashShares.Count == 3
        && o.HashShares[0] is > 0.15 and < 0.35 && o.HashShares[1] is > 0.15 and < 0.35 && o.HashShares[2] is > 0.4 and < 0.6;

    /// <summary>A binding made mid-stream reached every message published after it returned, and the first queue got all.</summary>
    public static bool Succeeded(RuntimeBindingOutcome o) =>
        o.AuditMissing == 0 && o.PublishedAfterBind > 0 && o.BillingCount == o.Published && o.AuditCount >= o.PublishedAfterBind;

    /// <summary>Each queue holds 25-byte pointers that resolve to every message, in less space than copies.</summary>
    public static bool Succeeded(StoreOnceOutcome o) =>
        o.EveryQueueResolves && o.PointerValueBytes == 25 && o.ExchangeLogBytes + o.PointerBytes < o.CopyBytes;

    /// <summary>Three reads (first, replay, after a restart) are the same.</summary>
    public static bool Succeeded(ReplayOutcome o) =>
        o.FirstRead.Count == 8 && o.FirstRead.SequenceEqual(o.Replay) && o.Replay.SequenceEqual(o.AfterRestart);

    /// <summary>The three unroutable cases behaved as specified.</summary>
    public static bool Succeeded(UnroutableOutcome o) =>
        o is { NoMatchRefused: true, NothingStored: true, AlternateCaught: true, DefaultExchangeRefused: true, DefaultExchangeDelivered: true };

    /// <summary>The tree routed every message, a queue reached twice got it once, and the cycle was refused.</summary>
    public static bool Succeeded(ExchangeTreeOutcome o) => o is { Mismatches: 0, CycleRefused: true, OrderEntryCopies: 1 };

    /// <summary>The fast keys finished before the slow key's first message did, and every key was processed in order.</summary>
    public static bool Succeeded(HeadOfLineOutcome o) =>
        o.FastDoneMs >= 0 && o.FastDoneMs < 5_000 && o.SlowDoneMs >= o.PerKey * 5_000L
        && o.Processed == (o.FastKeys + 1L) * o.PerKey && o is { OutOfOrder: 0, Duplicated: 0 };

    /// <summary>Both kills (session timeout and killed process) redelivered exactly the unacked messages and no acked one.</summary>
    public static bool Succeeded(MemberKillOutcome o) =>
        o.ExactlyTheUnacked && o.AckedRedelivered == 0 && o.Redelivered == o.Leased - o.Acked && o.Acked > 0 && o.DeclaredDeadAtSecond >= 45
        && o.ProcessExactlyTheUnacked && o.ProcessAckedRedelivered == 0 && o.ProcessRedelivered == o.ProcessLeased - o.ProcessAcked && o.ProcessAcked > 0;

    /// <summary>Half the partitions moved, each paused at most one message's processing time, and the kept ones never stopped.</summary>
    public static bool Succeeded(RebalanceOutcome o) =>
        o.Moved.Count == o.Partitions / 2 && o.Kept.Count == o.Partitions - o.Moved.Count
        && o.MaxMovedPauseMs is >= 0 and <= 300 && o.MaxKeptGapMs <= o.TickMs;

    /// <summary>The children went to the parent's owner only once it was drained, and every key stayed in order.</summary>
    public static bool Succeeded(SplitConsumeOutcome o) =>
        o.ChildrenToParentOwner && !o.ChildBeforeParentDrained && o.Processed == o.Expected && o is { OutOfOrder: 0, Duplicated: 0 };

    /// <summary>The partition split for consumer lag, after the sustain time, with the lag numbers in the decision.</summary>
    public static bool Succeeded(LagSplitOutcome o) =>
        o.Reason == Crossdock.Messaging.Autoscaling.AutoscaleReason.LagAboveLimit && o.LoadRatio > 1 && o.GrowthPerSecond > o.LimitPerSecond
        && o.SplitAtSecond - o.AboveSinceSecond >= 60 && o.Created == 2;

    /// <summary>The healthy keys finished within a second, each retry came within its backoff, and the message was dead-lettered.</summary>
    public static bool Succeeded(PoisonOutcome o) =>
        o.HealthyProcessed == (long)o.HealthyKeys * o.PerKey && o.HealthyDoneMs is >= 0 and < 1_000
        && o.FailedAtMs.Count == 5 && o.WaitedMs.Count == 4 && o.WaitedMs.Zip(o.BackoffMs).All(w => w.First <= w.Second + 100)
        && o.BackoffMs.SequenceEqual([1_000L, 2_000, 4_000, 8_000]) && o.DeadLettered && o.Held == o.PerKey - 1 && o.PoisonProcessed == 0;

    /// <summary>The letter has its reason and attempts, its key is parked while the others flow, and held messages are not lag growth.</summary>
    public static bool Succeeded(ParkedOutcome o) =>
        o is { Reason: "NACK", Detail: "cannot parse SKU", Attempts: 5, SourceOffset: 0, HealthyAfter: 100, PoisonDelivered: 0 }
        && o.HeaderNames.Contains("__dlq.attempts") && o.Held == 5 && o.Lag == o.HeldInLag;

    /// <summary>The attempt count and the park both survived restarts, and the letter was written once.</summary>
    public static bool Succeeded(RestartOutcome o) =>
        o.AttemptsBefore.SequenceEqual([1, 2]) && o.AttemptsAfter.SequenceEqual([3, 4, 5]) && o.ParkedAfterRestart && o.Letters == 1
        && o is { HealthyAfter: 1, PoisonDelivered: 0 };

    /// <summary>The redrive delivered the letter, then the held messages, in order, once each, and resolved the letter.</summary>
    public static bool Succeeded(RedriveOutcome o) =>
        o.Delivered.Count == 5 && o.FromDeadLetterQueue.SequenceEqual([true, false, false, false, false]) && o is { OutOfOrder: 0, Duplicated: 0, AfterwardsDelivered: 0 }
        && o.Status == DeadLetterStatus.Resolved;

    /// <summary>Each filter found its letters, the redrive, release and discard worked, and every action was audited with its actor.</summary>
    public static bool Succeeded(FiltersOutcome o) =>
        o.Letters == 6 && o.ByKey.Count == 1 && o.ByTime.Count == 2 && o.ByReason.Count == 2 && o.Redriven.SequenceEqual(o.ByReason)
        && o.ProcessedAfterRedrive.Count == 4 && o.ReleasedHeld.Count == 1 && o.DiscardedStatus == DeadLetterStatus.Resolved
        && o.Audit.Count(a => a.Code == "DEAD_LETTERED") == 6 && o.Audit.Count(a => a.Code == "REDRIVE_COMPLETED") == 2
        && o.Audit.Any(a => a is { Code: "RELEASED", Actor: "demo:on-call" }) && o.Audit.Any(a => a is { Code: "DISCARDED", Actor: "demo:on-call" })
        && o.Audit.Any(a => a is { Code: "REDRIVEN", Actor: "demo:operator" });

    /// <summary>Exactly the messages stamped at or after the time were processed again, once each, and the stragglers skipped.</summary>
    public static bool Succeeded(RewindTimeOutcome o) =>
        o.Expected == 40 && o.Redelivered == o.Expected && o.AllAtOrAfter && o is { StragglersSkipped: 2, StragglersAgain: 0, Duplicated: 0 };

    /// <summary>The parent and both children were rewound; the parent replayed whole before the children, keys in order.</summary>
    public static bool Succeeded(RewindSplitOutcome o) =>
        o.PartitionsRewound == 3 && o.Redelivered == 400 && o.FromParent == 200 && o.FirstChildIndex == 200 && o is { OutOfOrder: 0, Duplicated: 0 };

    /// <summary>Earliest read everything, latest nothing old, the time the last 3 rounds; each then read the new round.</summary>
    public static bool Succeeded(StartPositionOutcome o) =>
        o.Earliest == o.Published && o.Latest == 0 && o.Time == 3_000 && o is { EarliestNext: 1_000, LatestNext: 1_000, TimeNext: 1_000 };

    /// <summary>The shadow matched but for its one bug, was isolated, and was promoted after a drain with nothing skipped or doubled.</summary>
    public static bool Succeeded(ShadowOutcome o) =>
        o.LiveProcessed == 200 && o.ShadowProcessed == 200 && o.ShadowFlagged == 200 && o.ProductionWritesByShadow == 0
        && o is { Matches: 199, Mismatches: 1, MismatchLive: "total=40.00", MismatchShadow: "total=40", Missing: 0, Extra: 0, LatencyMedianMs: 25 }
        && o is { PublishRefused: true, ShipmentsFromShadow: 0, CommandRefused: true, DrainWaited: true, LeasesRevoked: 0, PromotedIsShadow: true }
        && o is { OldMembersGone: true, RedeliveredAfterPromotion: 0, ProcessedAfterPromotion: 10, ShipmentsAfterPromotion: 10 };

    /// <summary>Every action was audited once with its actor (a new shadow's start position too), and the superseded dead letter in the dead-letter audit too.</summary>
    public static bool Succeeded(ReplayAuditOutcome o) =>
        o.Actions.SequenceEqual([
            ("REWOUND", "ops:alice"), ("START_POSITION", "ops:bob"), ("START_POSITION", "ops:carol"), ("SHADOW_CREATED", "ops:carol"), ("SHADOW_COMPARED", "ops:carol"),
            ("PROMOTED", "ops:carol")])
        && o.DeadLetterActions.Contains(("DEAD_LETTERED", "system")) && o.DeadLetterActions.Contains(("SUPERSEDED", "ops:alice"))
        && o is { RewindPartitions: 1, Supersedes: 1, Promotions: 1 };

    /// <summary>Each message was delivered at its due tick, through the restart, once.</summary>
    public static bool Succeeded(ScheduleOutcome o) =>
        o.DueAt.Count == 3 && o.DueAt.All(d => o.DeliveredAt.TryGetValue(d.Key, out var at) && at == d.Value)
        && o is { RestartedAt: 50, WaitingAfterRestart: 2, Duplicates: 0 };

    /// <summary>The cancelled message was never delivered, the cancel survived a restart and was audited with its actor.</summary>
    public static bool Succeeded(CancelOutcome o) =>
        o is { Listed: 3, CancelledState: Scheduling.ScheduleState.Cancelled, CancelledBy: "demo:ops", CancelAgain: Scheduling.SchedulingErrorCode.AlreadyCancelled }
        && o is { ListedAfterRestart: 2, CancelReleased: Scheduling.SchedulingErrorCode.AlreadyReleased }
        && o.Delivered.Order(StringComparer.Ordinal).SequenceEqual(["order-2001", "order-2003"])
        && o.Audit.Count(a => a.Code == "SCHEDULED" && a.Actor == "demo:planner") == 3
        && o.Audit.Count(a => a.Code == "CANCELLED" && a.Actor == "demo:ops") == 1
        && o.Audit.Count(a => a.Code == "RELEASED" && a.Actor == "system") == 2;

    /// <summary>The expired messages were dead-lettered with reason EXPIRED, never delivered, and parked nothing.</summary>
    public static bool Succeeded(TtlOutcome o) =>
        o.Delivered.SequenceEqual(["order-3002", "order-3003"]) && o.DeliveredAfterExpiry.Count == 0
        && o.Letters.Count == 3 && o.Letters.All(l => l.Reason == Groups.FailureKind.Expired && l.Attempts == 1)
        && o.Letters.Select(l => (l.Key, l.Tick)).SequenceEqual([("order-3001", 3), ("order-3001", 15), ("order-3004", 15)])
        && o is { Expired: 3, Parked: 0 };

    /// <summary>High first: 4:2:1 in every 7 while every lane had a backlog, high done by 122, low waiting at most 6.</summary>
    public static bool Succeeded(PriorityOutcome o) =>
        o.Served.Length == 3 * o.PerLane && o.Served.StartsWith("HNHLHNH", StringComparison.Ordinal)
        && o.Served.LastIndexOf('H') + 1 == 122 && o.Served[..122].Count(c => c == 'L') == 17
        && o.Served.Split('L').SkipLast(1).All(g => g.Length <= 6)
        && o.Served.LastIndexOf('H') < o.Served.LastIndexOf('N') && o.Served.LastIndexOf('N') < o.Served.LastIndexOf('L');

    /// <summary>Every one of the 1,000 callers got its own reply, through three instances and three responders, with nothing late.</summary>
    public static bool Succeeded(RpcOutcome o) =>
        o is { Sent: 1_000, Replied: 1_000, Mismatched: 0, DistinctCorrelationIds: 1_000, LateReplies: 0, AuditRows: 0 }
        && o.PerInstance.SequenceEqual([334, 333, 333]) && o.PerResponder.Sum() == 1_000;

    /// <summary>The caller timed out with a typed error at exactly tick 2, and the late reply was recorded, not delivered.</summary>
    public static bool Succeeded(RpcTimeoutOutcome o) =>
        o is { WaitingOneMillisecondBefore: true, Error: Contracts.Messaging.RequestErrorCode.TimedOut, EndedAtTick: 2, StillAfterLateReply: Contracts.Messaging.RequestErrorCode.TimedOut }
        && o.EndRow is { } end && end.Contains("TIMED_OUT", StringComparison.Ordinal) && end.Contains("by system", StringComparison.Ordinal)
        && o.LateRow is { } late && late.Contains("TIMED_OUT", StringComparison.Ordinal) && late.Contains("replied by svc:stock-1", StringComparison.Ordinal);

    /// <summary>The cancelled request was never delivered: the other two were answered, and the skip and the cancel are audited.</summary>
    public static bool Succeeded(RpcCancelOutcome o) =>
        o is { CancelledResult: Contracts.Messaging.RequestErrorCode.Cancelled, Skips: 1 }
        && o.Handled.SequenceEqual(["SKU-0101", "SKU-0103"]) && o.Answered.SequenceEqual(["SKU-0101", "SKU-0103"])
        && o.EndRow is { } end && end.Contains("CANCELLED  by demo:web-user", StringComparison.Ordinal);

    /// <summary>The event waited in the outbox through the stop and was delivered once after the restart.</summary>
    public static bool Succeeded(OutboxRestartOutcome o) =>
        o is { OutboxRowsAtStop: 1, ReservedAtStop: 0, DeliveredAfterRestart: 1, Reserved: 5, OutboxRowsAfter: 0, InboxRows: 1 };

    /// <summary>Two deliveries of one event: handled once, skipped once, the stock reserved once.</summary>
    public static bool Succeeded(OutboxDuplicateOutcome o) =>
        o is { Deliveries: 2, Handled: 1, Skipped: 1, SameMessageId: true, Reserved: 3, InboxRows: 1 };

    /// <summary>Five failed attempts, then the letter (NACK, 5 attempts); the other order went through and nothing of the failing one was kept.</summary>
    public static bool Succeeded(OutboxPoisonOutcome o) =>
        o.FailedAttempts.SequenceEqual([1, 2, 3, 4, 5]) && o is { LetterReason: "NACK", LetterAttempts: 5, HealthyReserved: 4, PoisonReserved: 0 }
        && o.LetterDetail is not null && o.LetterDetail.Contains("no bin is set up for SKU-0666", StringComparison.Ordinal);

    /// <summary>The rolled-back order left nothing to publish; only the committed one was published and handled.</summary>
    public static bool Succeeded(OutboxRollbackOutcome o) =>
        o is { OrdersAfterRollback: 0, OutboxRowsAfterRollback: 0, PublishedByPass: 0, Published: 1, Handled: 1, HandledSku: "SKU-0200" };

    public static bool InTemporaryDirectory(Func<string, bool> run)
    {
        var directory = Path.Combine(Path.GetTempPath(), $"crossdock-demo-{Guid.NewGuid():N}");
        Directory.CreateDirectory(directory);
        try
        {
            return run(directory);
        }
        finally
        {
            try
            {
                Directory.Delete(directory, recursive: true);
            }
            catch (IOException)
            {
                // Best effort: the directory is in the temp folder.
            }
        }
    }
}
