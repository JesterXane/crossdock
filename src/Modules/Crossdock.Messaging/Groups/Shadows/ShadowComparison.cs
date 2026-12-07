using Crossdock.Messaging.Storage;

namespace Crossdock.Messaging.Groups.Shadows;

/// <summary>The message a handler result is for: its topic, partition and offset.</summary>
internal readonly record struct SourcePosition(Guid TopicId, Guid PartitionId, long Offset);

/// <summary>
/// A result a live or shadow handler emitted for one source message: its key, value and headers, and when it was emitted
/// (Unix ms). How results are stored (the hidden result topics) waits for approval; the comparison works on these.
/// </summary>
internal sealed record HandlerResult(SourcePosition Source, byte[]? Key, byte[]? Value, IReadOnlyList<RecordHeader> Headers, long EmittedAtMs);

/// <summary>A source message whose live and shadow results differ: both results.</summary>
internal sealed record ResultMismatch(SourcePosition Source, HandlerResult Live, HandlerResult Shadow);

/// <summary>
/// How much later the shadow's results came than the live ones, over the sources both answered (matches and mismatches), in
/// milliseconds; negative when the shadow was first. Zeros when there are none.
/// </summary>
internal sealed record ShadowLatency(int Count, long MinMs, long MedianMs, long P95Ms, long MaxMs, double MeanMs);

/// <summary>
/// The comparison of a shadow's results with the live group's: how many match, each mismatch with both values, the live
/// results the shadow has none for (missing), the shadow results with no live one (extra), and the latency. Results of the
/// same source emitted more than once (a redelivery) count once: the last one emitted; <see cref="Duplicates"/> counts the
/// others.
/// </summary>
internal sealed record ShadowReport(
    int Matches, IReadOnlyList<ResultMismatch> Mismatches, IReadOnlyList<HandlerResult> Missing, IReadOnlyList<HandlerResult> Extra, ShadowLatency Latency,
    int Duplicates);

/// <summary>
/// Joins live and shadow results by source position and compares them. Two results are equal when their keys, values and
/// headers are byte-identical, headers in the same order, after the headers named in the ignore list are removed from both
/// (names compared ordinally: header names are case-sensitive).
/// </summary>
internal static class ShadowComparison
{
    public static ShadowReport Compare(IEnumerable<HandlerResult> live, IEnumerable<HandlerResult> shadow, IReadOnlyCollection<string>? ignoredHeaders = null)
    {
        var ignored = new HashSet<string>(ignoredHeaders ?? [], StringComparer.Ordinal);
        var duplicates = 0;
        var liveBySource = Latest(live, ref duplicates);
        var shadowBySource = Latest(shadow, ref duplicates);

        var matches = 0;
        var mismatches = new List<ResultMismatch>();
        var missing = new List<HandlerResult>();
        var latencies = new List<long>();
        foreach (var (source, liveResult) in liveBySource.OrderBy(kv => kv.Key.TopicId).ThenBy(kv => kv.Key.PartitionId).ThenBy(kv => kv.Key.Offset))
        {
            if (!shadowBySource.TryGetValue(source, out var shadowResult))
            {
                missing.Add(liveResult);
                continue;
            }

            latencies.Add(shadowResult.EmittedAtMs - liveResult.EmittedAtMs);
            if (Equal(liveResult, shadowResult, ignored))
                matches++;
            else
                mismatches.Add(new ResultMismatch(source, liveResult, shadowResult));
        }

        var extra = shadowBySource
            .Where(kv => !liveBySource.ContainsKey(kv.Key))
            .OrderBy(kv => kv.Key.TopicId).ThenBy(kv => kv.Key.PartitionId).ThenBy(kv => kv.Key.Offset)
            .Select(kv => kv.Value)
            .ToList();
        return new ShadowReport(matches, mismatches, missing, extra, Latency(latencies), duplicates);
    }

    /// <summary>True when the results are byte-identical, ignoring the named headers.</summary>
    public static bool Equal(HandlerResult a, HandlerResult b, IReadOnlySet<string> ignoredHeaders)
    {
        if (!Same(a.Key, b.Key) || !Same(a.Value, b.Value))
            return false;
        var left = a.Headers.Where(h => !ignoredHeaders.Contains(h.Key)).ToList();
        var right = b.Headers.Where(h => !ignoredHeaders.Contains(h.Key)).ToList();
        if (left.Count != right.Count)
            return false;
        for (var i = 0; i < left.Count; i++)
        {
            if (!string.Equals(left[i].Key, right[i].Key, StringComparison.Ordinal) || !Same(left[i].Value, right[i].Value))
                return false;
        }

        return true;
    }

    private static bool Same(byte[]? a, byte[]? b) => a is null ? b is null : b is not null && a.AsSpan().SequenceEqual(b);

    private static Dictionary<SourcePosition, HandlerResult> Latest(IEnumerable<HandlerResult> results, ref int duplicates)
    {
        var latest = new Dictionary<SourcePosition, HandlerResult>();
        foreach (var result in results)
        {
            if (latest.TryGetValue(result.Source, out var seen))
            {
                duplicates++;
                if (result.EmittedAtMs < seen.EmittedAtMs)
                    continue;
            }

            latest[result.Source] = result;
        }

        return latest;
    }

    private static ShadowLatency Latency(List<long> values)
    {
        if (values.Count == 0)
            return new ShadowLatency(0, 0, 0, 0, 0, 0);
        values.Sort();
        return new ShadowLatency(values.Count, values[0], Rank(values, 50), Rank(values, 95), values[^1], values.Average());
    }

    /// <summary>The nearest-rank percentile of sorted values.</summary>
    private static long Rank(List<long> sorted, int percent)
    {
        var rank = (int)Math.Ceiling(percent / 100.0 * sorted.Count);
        return sorted[Math.Clamp(rank - 1, 0, sorted.Count - 1)];
    }
}
