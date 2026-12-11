using System.Diagnostics;
using System.Globalization;
using BenchmarkDotNet.Environments;
using Crossdock.Wire.Events;
using Crossdock.Wire.Requests;
using Crossdock.Wire;
using Crossdock.Eventing.Wire;
using Crossdock.Infrastructure.ChangeLog;
using Crossdock.Messaging.Groups;
using Crossdock.Messaging.RequestReply;
using Microsoft.Extensions.DependencyInjection;

namespace Crossdock.Messaging.Benchmarks;

/// <summary>A benchmark request (test data).</summary>
public sealed record BenchQuery([property: WireField(1)] string Sku, [property: WireField(2)] int Quantity) : IRequest<BenchQuote>
{
    public static string WireName => "bench.query";

    public static ushort WireVersion => 1;
}

/// <summary>The reply to a <see cref="BenchQuery"/>.</summary>
public sealed record BenchQuote([property: WireField(1)] string Sku, [property: WireField(2)] decimal UnitPrice) : IWireMessage
{
    public static string WireName => "bench.quote";

    public static ushort WireVersion => 1;
}

/// <summary>
/// Request/reply benchmarks (MSG 8), on the module wired as the app wires it, in real time:
/// <list type="bullet">
/// <item>round trip: N requests sent at once from three requester instances to a 4-partition topic, answered by three
/// members of one responder group (each polls, replies, acks); the time from each send to its reply, and the throughput;</item>
/// <item>timeout accuracy: requests nobody answers, with timeouts from 10 to 200 ms; how late each caller's timeout ends
/// after its deadline;</item>
/// <item>codec: encode and decode of a request on the MSG 8 wire format.</item>
/// </list>
/// Every reply is appended to its inbox with an fsync before it is acknowledged (the inbox's policy).
/// </summary>
internal static class RequestReplyBenchmarks
{
    public const string ReportPath = "BenchmarkDotNet.Artifacts/results/Crossdock.Messaging.Benchmarks.RequestReplyBenchmarks-report-github.md";

    public static async Task RunAsync()
    {
        var report = new List<string> { "```", "" };
        report.AddRange(HostEnvironmentInfo.GetCurrent().ToFormattedString());
        report.Add("Request/reply (MSG 8), real time. Replies are appended to the caller's inbox with an fsync before the append");
        report.Add("returns, then the caller's inbox read position is written to __consumer_offsets before the reply call returns;");
        report.Add("responders ack to __consumer_offsets before the ack returns.");
        report.AddRange(["", "```"]);

        await AddAsync(report, ["| Round trip | Requests at once | Seconds | Requests/s | p50 ms | p99 ms | max ms |", "| -- | --: | --: | --: | --: | --: | --: |"],
            () => RoundTripRowAsync(1),
            () => RoundTripRowAsync(100),
            () => RoundTripRowAsync(1_000),
            () => RoundTripRowAsync(5_000));
        await AddAsync(report, ["| Timeout accuracy | Requests | Timeouts | Late p50 ms | Late p99 ms | Late max ms |", "| -- | --: | -- | --: | --: | --: |"],
            TimeoutRowAsync);
        await AddAsync(report, ["| Codec | Operations | ns per encode | ns per decode | Bytes |", "| -- | --: | --: | --: | --: |"],
            () => Task.FromResult(CodecRow()));

        Directory.CreateDirectory(Path.GetDirectoryName(ReportPath)!);
        await File.WriteAllLinesAsync(ReportPath, report);
        Console.WriteLine();
        Console.WriteLine($"Report: {Path.GetFullPath(ReportPath)}");
    }

    private static async Task AddAsync(List<string> report, string[] header, params Func<Task<string>>[] rows)
    {
        report.Add("");
        report.AddRange(header);
        foreach (var line in header)
            Console.WriteLine(line);
        foreach (var row in rows)
        {
            var line = await row();
            Console.WriteLine(line);
            report.Add(line);
        }

        Console.WriteLine();
    }

    private static double Percentile(List<double> sorted, double p) => sorted[Math.Min(sorted.Count - 1, (int)Math.Ceiling(p * sorted.Count) - 1)];

    // ---- Round trip ----

    private static async Task<string> RoundTripRowAsync(int count)
    {
        await using var broker = await BenchmarkBroker.StartAsync();
        await broker.CreateTopicAsync("requests", 4);
        await broker.GroupAsync(c => c.HandleAsync(new CreateGroup("responders")));
        await broker.GroupAsync(c => c.HandleAsync(new Subscribe("responders", new SubscriptionTarget.Topic("requests"))));
        var rpc = broker.Services.GetRequiredService<RequestReplyBroker>();
        var instances = new RequesterInstance[3];
        for (var i = 0; i < instances.Length; i++)
            instances[i] = (await rpc.AttachAsync($"bench-{i}")).Value;
        var members = new GroupMember[3];
        for (var i = 0; i < members.Length; i++)
            members[i] = await broker.JoinAsync("responders");

        // Warm-up: one round trip per instance creates its inbox, outside the measurement.
        using (var warm = new CancellationTokenSource())
        {
            var warmServers = members.Select(m => ServeAsync(broker, m, warm.Token)).ToArray();
            foreach (var instance in instances)
                await (await SendAsync(instance, 0)).Reply;
            await warm.CancelAsync();
            await Task.WhenAll(warmServers);
        }

        using var stop = new CancellationTokenSource();
        var servers = members.Select(m => ServeAsync(broker, m, stop.Token)).ToArray();
        var latencies = new double[count];
        var clock = Stopwatch.StartNew();
        var calls = Enumerable.Range(0, count).Select(async i =>
        {
            var started = clock.Elapsed;
            var pending = await SendAsync(instances[i % instances.Length], i);
            var reply = await pending.Reply;
            if (reply.IsFailure || reply.Value.Sku != Sku(i))
                throw new InvalidOperationException($"Request {i} got {(reply.IsFailure ? reply.Error.Code.ToString() : reply.Value.Sku)}.");
            latencies[i] = (clock.Elapsed - started).TotalMilliseconds;
        }).ToArray();
        await Task.WhenAll(calls);
        var seconds = clock.Elapsed.TotalSeconds;
        await stop.CancelAsync();
        await Task.WhenAll(servers);

        var sorted = latencies.Order().ToList();
        return string.Create(CultureInfo.InvariantCulture,
            $"| 3 instances, 4 partitions, 3 responders | {count:N0} | {seconds:N2} | {count / seconds:N0} | {Percentile(sorted, 0.50):N1} | {Percentile(sorted, 0.99):N1} | {sorted[^1]:N1} |");
    }

    private static string Sku(int i) => "SKU-" + i.ToString("D5", CultureInfo.InvariantCulture);

    private static async Task<IPendingRequest<BenchQuote>> SendAsync(RequesterInstance instance, int i)
    {
        var sent = await instance.SendAsync<BenchQuery, BenchQuote>(new RequestTarget.Topic("requests"), new BenchQuery(Sku(i), i + 1), TimeSpan.FromMinutes(1), "benchmark");
        return sent.IsSuccess ? sent.Value : throw new InvalidOperationException(sent.Error.Message);
    }

    /// <summary>A responder: polls, replies to each request, acks the batch, until stopped.</summary>
    private static async Task ServeAsync(BenchmarkBroker broker, GroupMember member, CancellationToken stop)
    {
        while (!stop.IsCancellationRequested)
        {
            var polled = await member.PollAsync(100, TimeSpan.FromMilliseconds(20), CancellationToken.None);
            if (polled.IsFailure)
                throw new InvalidOperationException(polled.Error.Message);
            if (polled.Value.Count == 0)
                continue;
            await using (var scope = broker.Services.CreateAsyncScope())
            {
                scope.ServiceProvider.GetRequiredService<ActorContext>().Set("bench-responder");
                var deliveries = scope.ServiceProvider.GetRequiredService<RequestDeliveries>();
                foreach (var delivery in polled.Value)
                {
                    using var request = deliveries.Open<BenchQuery>(member, delivery).Value;
                    await request.ReplyAsync(new BenchQuote(request.Request.Sku, request.Request.Quantity * 1.25m));
                }
            }

            var acked = await member.AckAsync(polled.Value);
            if (acked.IsFailure)
                throw new InvalidOperationException(acked.Error.Message);
        }
    }

    // ---- Timeout accuracy ----

    private static async Task<string> TimeoutRowAsync()
    {
        const int count = 1_000;
        await using var broker = await BenchmarkBroker.StartAsync();
        await broker.CreateTopicAsync("nobody", 1);
        var rpc = broker.Services.GetRequiredService<RequestReplyBroker>();
        var instance = (await rpc.AttachAsync("bench-timeouts")).Value;
        await (await instance.SendAsync<BenchQuery, BenchQuote>(new RequestTarget.Topic("nobody"), new BenchQuery("warm", 1), TimeSpan.FromMilliseconds(1), "benchmark")).Value.Reply;

        var late = new double[count];
        var calls = Enumerable.Range(0, count).Select(async i =>
        {
            var timeout = TimeSpan.FromMilliseconds(10 + (i % 20 * 10)); // 10, 20, ... 200 ms
            var pending = (await instance.SendAsync<BenchQuery, BenchQuote>(new RequestTarget.Topic("nobody"), new BenchQuery(Sku(i), 1), timeout, "benchmark")).Value;
            var result = await pending.Reply;
            var endedAt = TimeProvider.System.GetUtcNow();
            if (result.IsSuccess || result.Error.Code != RequestErrorCode.TimedOut)
                throw new InvalidOperationException($"Request {i} did not time out.");
            late[i] = (endedAt - pending.Deadline).TotalMilliseconds;
        }).ToArray();
        await Task.WhenAll(calls);
        var sorted = late.Order().ToList();
        return string.Create(CultureInfo.InvariantCulture,
            $"| no responder, real clock | {count:N0} | 10 to 200 ms | {Percentile(sorted, 0.50):N1} | {Percentile(sorted, 0.99):N1} | {sorted[^1]:N1} |");
    }

    // ---- Codec ----

    private static string CodecRow()
    {
        const int operations = 1_000_000;
        var query = new BenchQuery("SKU-00042", 7);
        var bytes = WireMessages.Encode(query);
        for (var i = 0; i < 10_000; i++)
            _ = WireMessages.Decode<BenchQuery>(WireMessages.Encode(query));

        var clock = Stopwatch.StartNew();
        for (var i = 0; i < operations; i++)
            _ = WireMessages.Encode(query);
        var encodeNs = clock.Elapsed.TotalMilliseconds * 1_000_000 / operations;
        clock.Restart();
        for (var i = 0; i < operations; i++)
        {
            if (WireMessages.Decode<BenchQuery>(bytes).IsFailure)
                throw new InvalidOperationException("Decode failed.");
        }

        var decodeNs = clock.Elapsed.TotalMilliseconds * 1_000_000 / operations;
        return string.Create(CultureInfo.InvariantCulture, $"| bench.query v1 (a 9-character string and an int) | {operations:N0} | {encodeNs:N0} | {decodeNs:N0} | {bytes.Length} |");
    }
}
