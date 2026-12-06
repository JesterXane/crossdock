using Crossdock.Messaging.Topics;

namespace Crossdock.Messaging.Autoscaling;

internal enum SplitDecline
{
    /// <summary>One key is at least the hot-key ratio of the samples: splitting cannot spread it.</summary>
    HotKey,

    /// <summary>A child would get less than its minimum share of the sampled load.</summary>
    Unbalanced,

    /// <summary>The samples leave no valid split point inside the range.</summary>
    NoSplitPoint,
}

/// <summary>Where to split, and each child's share of the sampled load.</summary>
internal sealed record SplitPlan(IReadOnlyList<ulong> Points, IReadOnlyList<double> Shares);

/// <summary>A plan, or why there is none; with the largest single-key share of the samples (0 when there are none).</summary>
internal sealed record SplitPlanResult(SplitPlan? Plan, SplitDecline? Declined, double HotKeyShare, int Ways, string Detail);

/// <summary>
/// Chooses split points from the reservoir sample of key hashes: load-weighted quantiles (the weighted median for a 2-way
/// split), not the middle of the range. Declines when one key dominates or the result would be unbalanced.
/// </summary>
internal static class SplitPlanner
{
    /// <summary>
    /// Plans a split of <paramref name="range"/> into up to <paramref name="ways"/> children. A multi-way plan that fails
    /// the balance check is retried with fewer children, down to 2. Each child must get at least
    /// MinSideRatio × 2 / ways of the sampled load (30% for 2 ways, 15% each for 4 ways). Samples are weighted by their bytes
    /// when <paramref name="weightByBytes"/>, otherwise each counts once. Without samples (only keyless records, which the
    /// sticky partitioner spreads anyway) the range is split into equal widths.
    /// </summary>
    public static SplitPlanResult Plan(HashRange range, IReadOnlyList<KeySample> samples, int ways, AutoscaleSettings settings, bool weightByBytes)
    {
        ArgumentOutOfRangeException.ThrowIfLessThan(ways, 2);
        var inRange = samples.Where(s => range.Contains(s.Hash)).OrderBy(s => s.Hash).ToList();
        if (inRange.Count == 0)
        {
            if (range.Width < (UInt128)ways)
                return new SplitPlanResult(null, SplitDecline.NoSplitPoint, 0, ways, "the range is too narrow to split");
            return new SplitPlanResult(
                new SplitPlan(range.EqualSplitPoints(ways), Enumerable.Repeat(1.0 / ways, ways).ToList()), null, 0, ways,
                "no key samples: split into equal widths");
        }

        var hottest = inRange.GroupBy(s => s.Hash).Max(g => g.Count());
        var hotKeyShare = (double)hottest / inRange.Count;
        if (hotKeyShare >= settings.HotKeyRatio)
            return new SplitPlanResult(null, SplitDecline.HotKey, hotKeyShare, ways, $"one key is {Crossdock.Messaging.Autoscaling.Percent.Format(hotKeyShare, 1)} of {inRange.Count} samples");

        var weights = inRange.Select(s => weightByBytes ? Math.Max(s.Bytes, 1) : 1.0).ToArray();
        var total = weights.Sum();
        SplitPlanResult? last = null;
        for (var w = ways; w >= 2; w--)
        {
            var points = WeightedQuantiles(inRange, weights, total, w);
            if (points is null || !range.CanSplitAt(points, w - 1))
            {
                last = new SplitPlanResult(null, SplitDecline.NoSplitPoint, hotKeyShare, w, $"no {w}-way split point inside the range");
                continue;
            }

            var shares = Shares(range.SplitAt(points), inRange, weights, total);
            var minimum = settings.MinSideRatio * 2 / w;
            if (shares.All(s => s >= minimum))
                return new SplitPlanResult(new SplitPlan(points, shares), null, hotKeyShare, w, $"{w}-way split at weighted quantiles of {inRange.Count} samples");
            last = new SplitPlanResult(
                null, SplitDecline.Unbalanced, hotKeyShare, w,
                $"a {w}-way split gives shares {string.Join(", ", shares.Select(s => Percent.Format(s, 1)))}; each needs {Crossdock.Messaging.Autoscaling.Percent.Format(minimum, 1)}");
        }

        return last!;
    }

    /// <summary>The first hash after each weighted quantile q/w (q = 1 .. w-1): the sample reaching the quantile stays left.</summary>
    private static List<ulong>? WeightedQuantiles(List<KeySample> sorted, double[] weights, double total, int ways)
    {
        var points = new List<ulong>(ways - 1);
        var cumulative = 0.0;
        var index = 0;
        for (var q = 1; q < ways; q++)
        {
            var target = total * q / ways;
            while (index < sorted.Count && cumulative + weights[index] < target)
                cumulative += weights[index++];
            if (index >= sorted.Count)
                return null;
            // Include every sample of this hash on the left, so one key never straddles the point.
            var hash = sorted[index].Hash;
            while (index < sorted.Count && sorted[index].Hash == hash)
                cumulative += weights[index++];
            if (hash == ulong.MaxValue)
                return null;
            points.Add(hash + 1);
        }

        return points;
    }

    private static List<double> Shares(IReadOnlyList<HashRange> children, List<KeySample> samples, double[] weights, double total)
    {
        var shares = new double[children.Count];
        var child = 0;
        for (var i = 0; i < samples.Count; i++)
        {
            while (!children[child].Contains(samples[i].Hash))
                child++;
            shares[child] += weights[i] / total;
        }

        return [.. shares];
    }
}
