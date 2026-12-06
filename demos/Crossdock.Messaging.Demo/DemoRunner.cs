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
