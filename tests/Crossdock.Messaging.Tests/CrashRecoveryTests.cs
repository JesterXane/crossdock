using System.Diagnostics;
using System.Globalization;
using System.Runtime.InteropServices;
using Crossdock.Messaging.Storage;
using Xunit.Abstractions;

namespace Crossdock.Messaging.Tests;

/// <summary>
/// The ticket's Done-when: append 1,000,000 records from a child process, kill it at random moments (mid-batch, mid-roll,
/// wherever it happens to be), restart it each time, and finally read back every acknowledged record, in order, uncorrupted.
/// Segments are small (512 KiB), so the writer rolls about 140 times and kills land in rolls too.
/// </summary>
public sealed class CrashRecoveryTests(ITestOutputHelper output) : IDisposable
{
    private const long TotalRecords = 1_000_000;
    private const int SegmentBytes = 512 * 1024;
    private const int Kills = 6;
    private readonly TempDirectory _dir = new();

    public void Dispose() => _dir.Dispose();

    [Fact]
    public void A_million_records_survive_random_kills_of_the_writer_process()
    {
        var random = new Random(156);
        var lastAcknowledged = -1L;
        var restarts = 0;

        for (var run = 0; ; run++)
        {
            var killAfterAcks = run < Kills ? random.Next(300, 5000) : int.MaxValue;
            using var child = StartWriter(seed: random.Next());
            var acks = 0;
            var done = false;
            var started = false;

            while (child.StandardOutput.ReadLine() is { } line)
            {
                var parts = line.Split(' ');
                switch (parts[0])
                {
                    case "start":
                        started = true;
                        var logEnd = long.Parse(parts[1], CultureInfo.InvariantCulture);
                        output.WriteLine($"run {run}: start at {logEnd:N0} (clean {parts[2]}, zeroed {parts[3]} bytes)");
                        // Every record acknowledged before the kill must have survived it.
                        Assert.True(logEnd > lastAcknowledged, $"run {run} starts at {logEnd}, but {lastAcknowledged} was acknowledged");
                        if (run > 0)
                            Assert.Equal("False", parts[2]); // the killed writer left no clean-shutdown marker
                        break;
                    case "ack":
                        lastAcknowledged = Math.Max(lastAcknowledged, long.Parse(parts[1], CultureInfo.InvariantCulture));
                        if (++acks == killAfterAcks)
                        {
                            child.Kill(entireProcessTree: true);
                            restarts++;
                            output.WriteLine($"run {run}: killed after {acks} acks, last acknowledged offset so far {lastAcknowledged:N0}");
                        }

                        break;
                    case "done":
                        done = true;
                        break;
                }
            }

            // Acks still in the pipe when the kill landed were printed after their appends returned: they count too.
            Assert.True(child.WaitForExit(TimeSpan.FromMinutes(2)), "the writer did not exit");
            Assert.True(started, $"run {run} never started: {child.StandardError.ReadToEnd()}");
            if (done)
            {
                Assert.Equal(0, child.ExitCode);
                break;
            }

            Assert.True(run < Kills, $"run {run} ended without being killed: exit {child.ExitCode} {child.StandardError.ReadToEnd()}");
        }

        Assert.Equal(Kills, restarts);
        Assert.Equal(TotalRecords - 1, lastAcknowledged);

        using var log = PartitionLog.Open(_dir.Path, CrashWriterProgram.Config(SegmentBytes), TimeProvider.System);
        Assert.True(log.Recovery.CleanShutdown);
        Assert.Equal(TotalRecords, log.LogEndOffset);
        Assert.True(log.Segments.Count > 100, $"{log.Segments.Count} segments");

        var stopwatch = Stopwatch.StartNew();
        var next = 0L;
        while (next < TotalRecords)
        {
            var read = log.Read(next, maxBytes: 1024 * 1024).Value;
            foreach (var record in read.Records)
            {
                if (record.Offset != next
                    || TestRecords.Text(record.Key) != $"k{next}"
                    || !record.Value!.AsSpan().SequenceEqual(TestRecords.Value(next)))
                    Assert.Fail($"Record at {record.Offset} is not record {next}.");
                next++;
            }
        }

        output.WriteLine($"read back {next:N0} records in {stopwatch.ElapsedMilliseconds} ms from {log.Segments.Count} segments");
        Assert.Equal(TotalRecords, next);
    }

    private Process StartWriter(int seed)
    {
        var start = new ProcessStartInfo(DotnetHost())
        {
            RedirectStandardOutput = true,
            RedirectStandardError = true,
            UseShellExecute = false,
        };
        start.ArgumentList.Add("exec");
        start.ArgumentList.Add(typeof(CrashWriterProgram).Assembly.Location);
        start.ArgumentList.Add(CrashWriterProgram.Command);
        start.ArgumentList.Add(_dir.Path);
        start.ArgumentList.Add(SegmentBytes.ToString(CultureInfo.InvariantCulture));
        start.ArgumentList.Add(TotalRecords.ToString(CultureInfo.InvariantCulture));
        start.ArgumentList.Add(seed.ToString(CultureInfo.InvariantCulture));
        return Process.Start(start) ?? throw new InvalidOperationException("The writer process did not start.");
    }

    /// <summary>The dotnet host: the one dotnet test runs under, or the one next to this runtime.</summary>
    private static string DotnetHost()
    {
        var host = Environment.GetEnvironmentVariable("DOTNET_HOST_PATH");
        if (!string.IsNullOrEmpty(host) && File.Exists(host))
            return host;

        var root = Path.GetFullPath(Path.Combine(RuntimeEnvironment.GetRuntimeDirectory(), "..", "..", ".."));
        return Path.Combine(root, OperatingSystem.IsWindows() ? "dotnet.exe" : "dotnet");
    }
}
