using System.Diagnostics;
using System.Globalization;
using System.Runtime.InteropServices;
using System.Text;
using Crossdock.Messaging.Storage;

namespace Crossdock.Messaging.Demo;

/// <summary>
/// The writer process of the crash-recovery scenario: <c>child-writer &lt;directory&gt; &lt;segmentBytes&gt;
/// &lt;totalRecords&gt; &lt;batchDelayMs&gt; &lt;holdAfterRecords&gt;</c>. It opens the log (running recovery) and prints
/// "start &lt;logEnd&gt; &lt;cleanShutdown&gt; &lt;truncatedBytes&gt; &lt;scannedFrom&gt; &lt;stopReason&gt;", then appends
/// numbered records from the log end up to the total in batches of 1 to 64, printing "ack &lt;lastOffset&gt;" after each
/// append returns. At the total it closes the log cleanly and prints "done".
/// <para>
/// With holdAfterRecords above 0, once that many records are acknowledged it prints "hold" and waits, the log still
/// open, until it is killed: the scenario's kill then always lands on a writer that has not closed its log. Without the
/// hold, a fast machine can finish all the records and close the log cleanly before the kill arrives.
/// </para>
/// </summary>
internal static class ChildWriter
{
    public const string Command = "child-writer";

    public static LogConfig Config(int segmentBytes) => new() { SegmentBytes = segmentBytes, IndexIntervalBytes = 1024 };

    public static byte[] Key(long offset) => Encoding.UTF8.GetBytes($"order-{offset:D6}");

    public static byte[] Value(long offset) => Encoding.UTF8.GetBytes($"order {offset} for 12 crates, dock {offset % 7 + 1}");

    public static long Timestamp(long offset) => 1_767_225_600_000 + offset;

    public static int Run(string[] args)
    {
        if (args.Length != 6)
        {
            Console.Error.WriteLine($"usage: {Command} <directory> <segmentBytes> <totalRecords> <batchDelayMs> <holdAfterRecords>");
            return 2;
        }

        var directory = args[1];
        var segmentBytes = int.Parse(args[2], CultureInfo.InvariantCulture);
        var total = long.Parse(args[3], CultureInfo.InvariantCulture);
        var delayMs = int.Parse(args[4], CultureInfo.InvariantCulture);
        var holdAfter = long.Parse(args[5], CultureInfo.InvariantCulture);
        var output = Console.Out;
        var random = new Random(156);

        var log = PartitionLog.Open(directory, Config(segmentBytes), TimeProvider.System);
        var report = log.Recovery;
        output.WriteLine(string.Create(CultureInfo.InvariantCulture,
            $"start {log.LogEndOffset} {report.CleanShutdown} {report.TruncatedBytes} {report.ScannedFromPosition} {report.ActiveStop ?? "-"}"));
        output.Flush();

        var next = log.LogEndOffset;
        while (next < total)
        {
            var count = (int)Math.Min(random.Next(1, 65), total - next);
            var batch = new List<AppendRecord>(count);
            for (var i = 0; i < count; i++)
                batch.Add(new AppendRecord(Key(next + i), Value(next + i), Timestamp(next + i)));
            var result = log.Append(batch);
            if (result.IsFailure)
            {
                Console.Error.WriteLine(result.Error.Message);
                return 1;
            }

            next = result.Value.LastOffset + 1;
            output.WriteLine(string.Create(CultureInfo.InvariantCulture, $"ack {result.Value.LastOffset}"));
            output.Flush();
            if (holdAfter > 0 && next >= holdAfter)
            {
                output.WriteLine("hold");
                output.Flush();
                Thread.Sleep(Timeout.Infinite);
            }

            if (delayMs > 0)
                Thread.Sleep(delayMs);
        }

        log.Dispose();
        output.WriteLine("done");
        output.Flush();
        return 0;
    }

    /// <summary>Starts this program as a writer process, with its output redirected.</summary>
    public static Process Start(string directory, int segmentBytes, long totalRecords, int batchDelayMs, long holdAfterRecords)
    {
        var (fileName, prefix) = SelfCommand();
        var start = new ProcessStartInfo(fileName)
        {
            RedirectStandardOutput = true,
            RedirectStandardError = true,
            UseShellExecute = false,
        };
        foreach (var argument in prefix)
            start.ArgumentList.Add(argument);
        start.ArgumentList.Add(Command);
        start.ArgumentList.Add(directory);
        start.ArgumentList.Add(segmentBytes.ToString(CultureInfo.InvariantCulture));
        start.ArgumentList.Add(totalRecords.ToString(CultureInfo.InvariantCulture));
        start.ArgumentList.Add(batchDelayMs.ToString(CultureInfo.InvariantCulture));
        start.ArgumentList.Add(holdAfterRecords.ToString(CultureInfo.InvariantCulture));
        return Process.Start(start) ?? throw new InvalidOperationException("The writer process did not start.");
    }

    /// <summary>
    /// How to start this program again: its own executable when it runs as one, otherwise "dotnet exec" with this assembly
    /// (when it runs under dotnet, or inside a test host).
    /// </summary>
    internal static (string FileName, string[] Prefix) SelfCommand()
    {
        var assembly = typeof(ChildWriter).Assembly.Location;
        var processPath = Environment.ProcessPath;
        if (processPath is not null
            && string.Equals(Path.GetFileNameWithoutExtension(processPath), Path.GetFileNameWithoutExtension(assembly), StringComparison.OrdinalIgnoreCase))
        {
            return (processPath, []);
        }

        return (DotnetHost(), ["exec", assembly]);
    }

    private static string DotnetHost()
    {
        var host = Environment.GetEnvironmentVariable("DOTNET_HOST_PATH");
        if (!string.IsNullOrEmpty(host) && File.Exists(host))
            return host;
        if (Environment.ProcessPath is { } path && Path.GetFileNameWithoutExtension(path) == "dotnet")
            return path;
        var root = Path.GetFullPath(Path.Combine(RuntimeEnvironment.GetRuntimeDirectory(), "..", "..", ".."));
        return Path.Combine(root, OperatingSystem.IsWindows() ? "dotnet.exe" : "dotnet");
    }
}
