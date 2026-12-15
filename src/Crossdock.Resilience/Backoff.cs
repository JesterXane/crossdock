namespace Crossdock.Resilience;

/// <summary>
/// The shared exponential backoff with full jitter (wiki ARCH-Resilience-Policy-Format, "Backoff and jitter"), used by
/// the pipeline and by MSG 5's redelivery (decision 31).
/// </summary>
public static class Backoff
{
    /// <summary>
    /// The k-th backoff (k from 0): <c>min(max, floor(initial × m^k / 100^k))</c>, exact in integers, with the
    /// multiplier <paramref name="multiplierHundredths"/> in hundredths.
    /// </summary>
    public static long Ms(long initialMs, long maxMs, int multiplierHundredths, int k)
    {
        ArgumentOutOfRangeException.ThrowIfNegative(initialMs);
        ArgumentOutOfRangeException.ThrowIfNegative(maxMs);
        ArgumentOutOfRangeException.ThrowIfNegative(multiplierHundredths);
        ArgumentOutOfRangeException.ThrowIfNegative(k);
        var max = (UInt128)(ulong)maxMs;
        var num = (UInt128)(ulong)initialMs;
        UInt128 den = 1;
        for (var i = 0; i < k; i++)
        {
            if (num / den >= max)
                return maxMs;
            num *= (uint)multiplierHundredths;
            den *= 100;
        }
        var b = num / den;
        return b >= max ? maxMs : (long)(ulong)b;
    }

    /// <summary>The k-th backoff of a retry stage.</summary>
    public static long Ms(RetryStage retry, int k) =>
        Ms(retry.InitialBackoffMs, retry.MaxBackoffMs, retry.MultiplierHundredths, k);

    /// <summary>AWS's full jitter: a wait drawn uniformly from 0 to <paramref name="backoffMs"/>, both included.</summary>
    public static long FullJitter(long backoffMs, IJitterSource source)
    {
        ArgumentOutOfRangeException.ThrowIfNegative(backoffMs);
        return (long)source.InRange(0, (ulong)backoffMs);
    }
}
