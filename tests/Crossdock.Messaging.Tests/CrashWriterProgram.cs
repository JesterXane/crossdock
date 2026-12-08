using System.Globalization;
using Crossdock.Messaging.Storage;

namespace Crossdock.Messaging.Tests;

/// <summary>
/// The entry point of this assembly when the crash test runs it as a child process:
/// <c>crash-writer &lt;directory&gt; &lt;segmentBytes&gt; &lt;totalRecords&gt; &lt;seed&gt;</c>.
/// It opens the log (running recovery), prints "start &lt;logEndOffset&gt; &lt;clean&gt; &lt;truncatedBytes&gt;", then appends the
/// numbered records from the log end to totalRecords in random batch sizes, printing "ack &lt;lastOffset&gt;" after each
/// append returns. The parent kills it at random moments. When it reaches the total it closes the log cleanly and
/// prints "done".
/// </summary>
internal static class CrashWriterProgram
{
    public const string Command = "crash-writer";

    public static LogConfig Config(int segmentBytes) => new()
    {
        SegmentBytes = segmentBytes,
        IndexIntervalBytes = 4096,
    };

    public static int Main(string[] args)
    {
        if (args.Length == 2 && args[0] == Groups.GroupMemberProgram.Command)
            return Groups.GroupMemberProgram.RunAsync(args[1]).GetAwaiter().GetResult();
        if (args.Length == 3 && args[0] == Groups.DeadLetterMemberProgram.Command)
            return Groups.DeadLetterMemberProgram.RunAsync(args[1], args[2]).GetAwaiter().GetResult();
        if (args.Length == 3 && args[0] == Groups.ReplayMemberProgram.Command)
            return Groups.ReplayMemberProgram.RunAsync(args[1], args[2]).GetAwaiter().GetResult();
        if (args.Length == 3 && args[0] == Scheduling.SchedulingMemberProgram.Command)
            return Scheduling.SchedulingMemberProgram.RunAsync(args[1], args[2]).GetAwaiter().GetResult();
        if (args.Length == 3 && args[0] == RequestReply.RequestReplyMemberProgram.Command)
            return RequestReply.RequestReplyMemberProgram.RunAsync(args[1], args[2]).GetAwaiter().GetResult();
        if (args.Length == 3 && args[0] == Events.OutboxMemberProgram.Command)
            return Events.OutboxMemberProgram.RunAsync(args[1], args[2]).GetAwaiter().GetResult();
        if (args.Length == 3 && args[0] == Exchanges.ExchangeWriterProgram.Command)
            return Exchanges.ExchangeWriterProgram.RunAsync(args[1], int.Parse(args[2], CultureInfo.InvariantCulture)).GetAwaiter().GetResult();
        if (args.Length != 5 || args[0] != Command)
        {
            Console.Error.WriteLine($"usage: {Command} <directory> <segmentBytes> <totalRecords> <seed>");
            return 2;
        }

        var directory = args[1];
        var segmentBytes = int.Parse(args[2], CultureInfo.InvariantCulture);
        var total = long.Parse(args[3], CultureInfo.InvariantCulture);
        var random = new Random(int.Parse(args[4], CultureInfo.InvariantCulture));
        var output = Console.Out;

        var log = PartitionLog.Open(directory, Config(segmentBytes), TimeProvider.System);
        output.WriteLine(string.Create(CultureInfo.InvariantCulture,
            $"start {log.LogEndOffset} {log.Recovery.CleanShutdown} {log.Recovery.TruncatedBytes}"));
        output.Flush();

        var next = log.LogEndOffset;
        while (next < total)
        {
            var count = (int)Math.Min(random.Next(1, 65), total - next);
            var result = log.Append(TestRecords.Range(next, count, timestamp: 1_700_000_000_000 + next));
            if (result.IsFailure)
            {
                Console.Error.WriteLine(result.Error.Message);
                return 1;
            }

            next = result.Value.LastOffset + 1;
            output.WriteLine(string.Create(CultureInfo.InvariantCulture, $"ack {result.Value.LastOffset}"));
            output.Flush();
        }

        log.Dispose();
        output.WriteLine("done");
        output.Flush();
        return 0;
    }
}
