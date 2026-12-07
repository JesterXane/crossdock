using System.Diagnostics;
using System.Globalization;
using Crossdock.Messaging.Storage;
using static Crossdock.Messaging.Demo.Narrator;

namespace Crossdock.Messaging.Demo.Scenarios;

/// <summary>What the crash-recovery scenario found.</summary>
internal sealed record CrashRecoveryOutcome(
    long LastAcknowledgedBeforeKill,
    long TornBatchBytes,
    bool CleanShutdownAfterKill,
    long TruncatedBytes,
    long RecoveredLogEnd,
    long RecordsReadBack,
    bool EveryRecordMatches,
    long FinalLogEnd);

/// <summary>
/// A writer process appends to a log and is killed mid-stream. The tail of the active segment is then torn by hand, as a
/// power loss during a write would leave it (a kill alone rarely lands inside a batch). The writer starts again: recovery
/// validates the active segment, truncates the torn bytes and resumes after the last whole batch. Every acknowledged
/// record is read back.
/// </summary>
internal sealed class CrashRecoveryScenario(Narrator narrator, string directory)
{
    public int SegmentBytes { get; init; } = 64 * 1024;

    public long TotalRecords { get; init; } = 20_000;

    public long KillAfterRecords { get; init; } = 7_500;

    public int BatchDelayMs { get; init; } = 1;

    public CrashRecoveryOutcome Run()
    {
        var n = narrator;
        n.Title("Crash recovery: kill the writer, tear the tail, recover");

        n.Step("A writer process appends to a new partition log");
        n.Say($"Log directory: {n.Dim(Path.GetFileName(directory))} in the temporary folder.");
        n.Say($"Segments of {N(SegmentBytes / 1024)} KiB, so the writer rolls to new segment files as it goes.");
        n.Say($"It appends records order-000000, order-000001, ... in batches of 1 to 64, and reports each acknowledged offset.");

        long lastAck;
        using (var writer = ChildWriter.Start(directory, SegmentBytes, TotalRecords, BatchDelayMs, holdAfterRecords: KillAfterRecords))
        {
            var start = ReadStart(writer);
            n.Say($"Writer started (process {writer.Id}); the log is empty, so it begins at offset {N(start.LogEnd)}.");
            lastAck = Pump(writer, stopAfter: KillAfterRecords);

            writer.Kill(entireProcessTree: true);
            writer.WaitForExit();

            // Acknowledgements the writer sent before it died may still be in the pipe: the last one counts.
            foreach (var line in writer.StandardOutput.ReadToEnd().Split('\n', StringSplitOptions.TrimEntries))
            {
                if (line.StartsWith("ack ", StringComparison.Ordinal))
                    lastAck = Math.Max(lastAck, long.Parse(line.AsSpan(4), CultureInfo.InvariantCulture));
            }

            n.Alert("KILL", $"Killed the writer process (no shutdown, no flush). The last offset it acknowledged: {n.Bold(N(lastAck))}.");
        }

        n.Step("Look at the files the killed writer left");
        ListSegments();
        n.Say($"There is no {LogFiles.CleanShutdownMarker} marker: the next open knows the log was not closed cleanly.");

        n.Step("Tear the tail, as a power loss in the middle of a write would");
        var torn = TearTail(lastAck);
        n.Say($"Write the first {N(torn.Bytes)} bytes of a {N(torn.BatchBytes)}-byte batch (offsets {N(torn.FirstOffset)} to {N(torn.LastOffset)})");
        n.Say($"at position {N(torn.Position)} of {n.Dim(Path.GetFileName(torn.File))}, right after the last whole batch.");
        if (torn.NewSegment)
            n.Say("The last segment was full, so this is the first batch of a new segment file, as if the crash came just after a roll.");
        n.Say("Those offsets were never acknowledged; the bytes are half a batch with a CRC that cannot match.");

        n.Step("Start the writer again: opening the log runs recovery");
        Start restarted;
        long finalAck;
        using (var writer = ChildWriter.Start(directory, SegmentBytes, TotalRecords, BatchDelayMs, holdAfterRecords: 0))
        {
            restarted = ReadStart(writer);
            n.Say($"Clean shutdown marker: {(restarted.CleanShutdown ? n.Green("found") : n.Yellow("missing"))}, so every batch of the active segment is validated from position {N(restarted.ScannedFrom)}.");
            n.Say($"The scan stopped at the torn batch: {n.Yellow(restarted.StopReason)}.");
            n.Good($"Truncated {n.Bold(N(restarted.TruncatedBytes))} bytes after the last whole batch (zeroed, so they can never be read).");
            if (restarted.LogEnd > lastAck)
                n.Good($"The log resumes at offset {n.Bold(N(restarted.LogEnd))}: every acknowledged offset (up to {N(lastAck)}) survived the kill.");
            else
                n.Bad($"The log resumes at offset {N(restarted.LogEnd)}, but offset {N(lastAck)} was acknowledged.");

            n.Say($"The writer carries on to {N(TotalRecords)} records and closes the log cleanly.");
            finalAck = Pump(writer, stopAfter: long.MaxValue);
            writer.WaitForExit();
        }

        n.Step("Read every record back");
        var (count, matches) = ReadBack();
        if (matches && count == TotalRecords)
            n.Good($"Read back {n.Bold(N(count))} records, offsets 0 to {N(count - 1)} in order, each with the key and value that was written.");
        else
            n.Bad($"Read back {N(count)} records of {N(TotalRecords)}; contents match: {matches}.");
        n.Pause(1500);

        // The log end the restarted writer reached: its last acknowledgement, or where recovery left the log when there was
        // nothing left to append.
        var finalLogEnd = Math.Max(finalAck + 1, restarted.LogEnd);
        return new CrashRecoveryOutcome(lastAck, torn.Bytes, restarted.CleanShutdown, restarted.TruncatedBytes, restarted.LogEnd, count, matches, finalLogEnd);
    }

    private sealed record Start(long LogEnd, bool CleanShutdown, long TruncatedBytes, int ScannedFrom, string StopReason);

    private static Start ReadStart(Process writer)
    {
        var line = writer.StandardOutput.ReadLine() ?? throw new InvalidOperationException($"The writer ended early: {writer.StandardError.ReadToEnd()}");
        var parts = line.Split(' ', 6);
        if (parts.Length < 6 || parts[0] != "start")
            throw new InvalidOperationException($"Unexpected writer output: {line}");
        return new Start(
            long.Parse(parts[1], CultureInfo.InvariantCulture),
            bool.Parse(parts[2]),
            long.Parse(parts[3], CultureInfo.InvariantCulture),
            int.Parse(parts[4], CultureInfo.InvariantCulture),
            parts[5]);
    }

    /// <summary>Reads acknowledgements until <paramref name="stopAfter"/> records are acknowledged or the writer ends.</summary>
    private long Pump(Process writer, long stopAfter)
    {
        var lastAck = -1L;
        var shown = Stopwatch.StartNew();
        while (writer.StandardOutput.ReadLine() is { } line)
        {
            if (line is "done" or "hold")
                break;
            if (!line.StartsWith("ack ", StringComparison.Ordinal))
                continue;
            lastAck = long.Parse(line.AsSpan(4), CultureInfo.InvariantCulture);
            if (shown.ElapsedMilliseconds >= 60)
            {
                narrator.Progress($"acknowledged: {narrator.Bold(N(lastAck + 1))} records");
                shown.Restart();
            }

            if (lastAck + 1 >= stopAfter)
                break;
        }

        narrator.Progress($"acknowledged: {narrator.Bold(N(lastAck + 1))} records (last offset {N(lastAck)})");
        narrator.EndProgress();
        return lastAck;
    }

    private void ListSegments()
    {
        var files = Directory.GetFiles(directory, "*" + LogFiles.LogExtension).Order(StringComparer.Ordinal).ToList();
        narrator.DataHeader($"{"segment file",-26} {"bytes",9}");
        var shown = files.Count <= 6 ? files : [.. files.Take(2), "...", .. files.TakeLast(3)];
        foreach (var file in shown)
        {
            if (file == "...")
            {
                narrator.Data(narrator.Dim($"... {files.Count - 5} more closed segments ..."));
                continue;
            }

            var active = file == files[^1];
            var size = new FileInfo(file).Length;
            narrator.Data($"{Path.GetFileName(file),-26} {N(size),9}  {(active ? narrator.Yellow("active: preallocated, data then zeros") : narrator.Dim("closed: truncated to its data"))}");
        }

        narrator.Pause(1200);
        narrator.Say($"{N(files.Count)} segments. Closed ones were flushed and truncated when they rolled; the active one was being written.");
    }

    private sealed record TornWrite(string File, int Position, int Bytes, int BatchBytes, long FirstOffset, long LastOffset, bool NewSegment);

    /// <summary>Writes the first half of the next batch after the last whole batch of the active segment.</summary>
    private TornWrite TearTail(long lastAck)
    {
        var file = Directory.GetFiles(directory, "*" + LogFiles.LogExtension).Order(StringComparer.Ordinal).Last();
        var data = File.ReadAllBytes(file);
        var position = 0;
        var next = long.Parse(Path.GetFileNameWithoutExtension(file), CultureInfo.InvariantCulture);
        while (position < data.Length && RecordBatch.Check(data.AsSpan(position), out var header) == BatchCheck.Valid)
        {
            position += header.TotalSize;
            next = header.NextOffset;
        }

        if (next <= lastAck)
            throw new InvalidOperationException($"The active segment ends at offset {next}, before the acknowledged offset {lastAck}.");

        var records = Enumerable.Range(0, 20)
            .Select(i => new LogRecord(next + i, ChildWriter.Timestamp(next + i), ChildWriter.Key(next + i), ChildWriter.Value(next + i), []))
            .ToList();
        var batch = new byte[RecordBatch.SizeOf(records)];
        RecordBatch.Write(batch, records);
        var bytes = batch.Length / 2;
        var newSegment = data.Length - position < bytes;
        if (newSegment)
        {
            // No room left in the last segment: the next append would have rolled, so the torn write is the first batch
            // of a new segment file, created (preallocated with zeros) as a roll creates it.
            file = LogFiles.LogPath(directory, next);
            position = 0;
            using var created = new FileStream(file, FileMode.CreateNew, FileAccess.Write);
            created.SetLength(SegmentBytes);
        }

        using (var stream = new FileStream(file, FileMode.Open, FileAccess.Write, FileShare.ReadWrite))
        {
            stream.Position = position;
            stream.Write(batch, 0, bytes);
        }

        return new TornWrite(file, position, bytes, batch.Length, next, next + records.Count - 1, newSegment);
    }

    private (long Count, bool Matches) ReadBack()
    {
        using var log = PartitionLog.Open(directory, ChildWriter.Config(SegmentBytes), TimeProvider.System);
        var expected = 0L;
        var matches = true;
        var samples = new List<LogRecord>();
        var offset = log.LogStartOffset;
        while (offset < log.LogEndOffset)
        {
            var read = log.Read(offset).Value;
            foreach (var record in read.Records)
            {
                matches &= record.Offset == expected
                    && record.Key.AsSpan().SequenceEqual(ChildWriter.Key(expected))
                    && record.Value.AsSpan().SequenceEqual(ChildWriter.Value(expected));
                if (expected < 3 || expected >= TotalRecords - 3)
                    samples.Add(record);
                expected++;
            }

            offset = read.NextOffset;
        }

        narrator.DataHeader($"{"offset",8}  {"key",-13} value");
        foreach (var record in samples)
        {
            if (record.Offset == TotalRecords - 3 && samples.Count > 3)
                narrator.Data(narrator.Dim($"{"...",8}"));
            narrator.Data($"{N(record.Offset),8}  {narrator.Cyan(System.Text.Encoding.UTF8.GetString(record.Key!).PadRight(13))} {System.Text.Encoding.UTF8.GetString(record.Value!)}");
        }

        narrator.Pause(800);
        return (expected, matches);
    }
}
