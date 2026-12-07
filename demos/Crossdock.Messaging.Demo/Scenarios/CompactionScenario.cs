using System.Text;
using Crossdock.Messaging.Storage;
using static Crossdock.Messaging.Demo.Narrator;

namespace Crossdock.Messaging.Demo.Scenarios;

/// <summary>The log's contents at one moment: (offset, key, value or null for a tombstone) and the segment count.</summary>
internal sealed record LogContents(IReadOnlyList<(long Offset, string Key, string? Value)> Records, int Segments);

/// <summary>What the compaction scenario found.</summary>
internal sealed record CompactionOutcome(LogContents Before, LogContents AfterCompaction, LogContents AfterTombstoneRetention, long RecordsRemoved, long TombstonesRemoved);

/// <summary>
/// A compacted log with several versions of each key and one deleted key (a tombstone). The first compaction keeps only
/// the latest record of each key, the tombstone included; once delete.retention.ms has passed, the next one removes the
/// tombstone too. Segments and records are shown before and after each step.
/// </summary>
internal sealed class CompactionScenario(Narrator narrator, string directory)
{
    public long DeleteRetentionMs { get; init; } = 3000;

    private static readonly (string Key, string? Value)[] Writes =
    [
        ("customer-1", "city=Leeds"),
        ("customer-2", "city=Hull"),
        ("customer-3", "city=Ely"),
        ("customer-1", "city=York"),
        ("customer-4", "city=Diss"),
        ("customer-3", "city=Rye"),
        ("customer-2", "city=Kent"),
        ("customer-1", "city=Bath"),
        ("customer-3", "city=Wells"),
        ("customer-5", "city=Ripon"),
        ("customer-4", "city=Cork"),
        ("customer-2", null),
    ];

    public CompactionOutcome Run()
    {
        var n = narrator;
        n.Title("Compaction: the latest record per key, then the tombstone goes");
        var config = new LogConfig
        {
            SegmentBytes = LogConfig.MinSegmentBytes,
            CleanupPolicy = CleanupPolicy.Compact,
            MinCleanableDirtyRatio = 0,
            DeleteRetentionMs = DeleteRetentionMs,
        };
        var map = new OffsetMap(1024 * 1024);

        using var log = PartitionLog.Open(directory, config, TimeProvider.System);
        n.Step("Write customer addresses to a compacted log, one record per append");
        n.Say($"cleanup.policy=compact, segments of {N(config.SegmentBytes)} bytes, delete.retention.ms={N(DeleteRetentionMs)}.");
        n.Say($"customer-1 and customer-3 move twice, customer-2 moves and is then deleted: a record with no value, a {n.Red("tombstone")}.");
        foreach (var (key, value) in Writes)
        {
            var result = log.Append([new AppendRecord(Encoding.UTF8.GetBytes(key), value is null ? null : Encoding.UTF8.GetBytes(value))]);
            if (result.IsFailure)
                throw new InvalidOperationException(result.Error.Message);
        }

        log.Roll(); // compaction only touches closed segments
        var before = Dump(log, "Before compaction");

        n.Step("Compact");
        var first = log.Compact(map);
        n.Good($"Removed {n.Bold(N(first.RecordsRemoved))} records that a later record of the same key replaced; segments {N(first.SegmentsBefore - 1)} -> {N(first.SegmentsAfter - 1)} (plus the empty active one).");
        var after = Dump(log, "After compaction");
        n.Say("One record per key, each the latest, with its original offset: offsets never change, so gaps appear.");
        n.Say("customer-2's tombstone stays for delete.retention.ms: a consumer reading from the start still sees the delete.");

        n.Step($"Wait for delete.retention.ms ({N(DeleteRetentionMs)} ms), then compact again");
        var waited = 0L;
        while (waited < DeleteRetentionMs + 100)
        {
            var slice = Math.Min(250, DeleteRetentionMs + 100 - waited);
            Thread.Sleep(TimeSpan.FromMilliseconds(slice));
            waited += slice;
            n.Progress($"waited {N(waited)} ms");
        }

        n.EndProgress();
        var second = log.Compact(map);
        n.Good($"Removed {n.Bold(N(second.TombstonesRemoved))} tombstone whose retention had run out.");
        var final = Dump(log, "After the tombstone's retention");
        n.Say("customer-2 is gone for good; every other key keeps its latest value at its original offset.");
        n.Pause(1500);

        return new CompactionOutcome(before, after, final, first.RecordsRemoved, second.TombstonesRemoved);
    }

    private LogContents Dump(PartitionLog log, string heading)
    {
        var n = narrator;
        var records = new List<LogRecord>();
        var offset = log.LogStartOffset;
        while (offset < log.LogEndOffset)
        {
            var read = log.Read(offset).Value;
            records.AddRange(read.Records);
            offset = read.NextOffset;
        }

        var closed = log.Segments.Where(s => !s.IsActive).ToList();
        n.Output.WriteLine();
        n.Output.WriteLine($"  {n.Paint("1;4", heading)}");
        n.DataHeader($"{"segment",-8} {"offsets",-9} {"bytes",5}   {"offset",6}  {"key",-10}  value");
        foreach (var segment in closed)
        {
            var inSegment = records.Where(r => r.Offset >= segment.BaseOffset && r.Offset < segment.NextOffset).ToList();
            var label = $"{LogFiles.Name(segment.BaseOffset)[^4..]}.log";
            var range = $"{segment.BaseOffset}-{segment.NextOffset - 1}";
            for (var i = 0; i < Math.Max(inSegment.Count, 1); i++)
            {
                var left = i == 0 ? $"{label,-8} {range,-9} {N(segment.Size),5}" : new string(' ', 24);
                if (inSegment.Count == 0)
                {
                    n.Data($"{left}   {n.Dim("(no records)")}");
                    continue;
                }

                var record = inSegment[i];
                var key = Encoding.UTF8.GetString(record.Key!);
                var value = record.Value is null ? n.Red("(tombstone)") : Encoding.UTF8.GetString(record.Value);
                n.Data($"{left}   {N(record.Offset),6}  {n.Cyan(key.PadRight(10))}  {value}");
            }
        }

        n.Pause(1800);
        return new LogContents(
            records.Select(r => (r.Offset, Encoding.UTF8.GetString(r.Key!), r.Value is null ? null : Encoding.UTF8.GetString(r.Value))).ToList(),
            closed.Count);
    }
}
