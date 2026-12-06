using Crossdock.Messaging.Demo.Scenarios;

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
