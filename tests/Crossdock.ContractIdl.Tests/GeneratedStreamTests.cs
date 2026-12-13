using System.Reflection;
using System.Runtime.CompilerServices;
using Crossdock.Kernel;
using Crossdock.Streams.Contracts;

namespace Crossdock.ContractIdl.Tests;

/// <summary>
/// Uses the golden C# that arch-idlgen generates for format 2's <c>streams.cxi</c> (ARCH 7, JAM-674; wiki
/// ARCH-Contract-IDL-Format, "Format 2: streams"): a streamed result or parameter is an
/// <see cref="IAsyncEnumerable{T}"/>, an error on a server stream comes before it, and the interface can be
/// implemented and called.
/// </summary>
public class GeneratedStreamTests
{
    private static Reading Reading(int n) => new("s1", n, null);

    private static async IAsyncEnumerable<T> Items<T>(
        IEnumerable<T> items, [EnumeratorCancellation] CancellationToken cancellationToken = default)
    {
        foreach (var item in items)
        {
            cancellationToken.ThrowIfCancellationRequested();
            await Task.Yield();
            yield return item;
        }
    }

    private sealed class Fake : ITelemetry
    {
        public IAsyncEnumerable<Reading> WatchAsync(string sensor, CancellationToken cancellationToken = default) =>
            Items(Enumerable.Range(1, 3).Select(Reading), cancellationToken);

        public Task<Result<IAsyncEnumerable<Reading>, StreamError>> WatchCheckedAsync(
            string sensor, bool? stream, CancellationToken cancellationToken = default) =>
            Task.FromResult(sensor == "s1"
                ? Result<IAsyncEnumerable<Reading>, StreamError>.Success(Items(Enumerable.Range(1, 2).Select(Reading)))
                : Result<IAsyncEnumerable<Reading>, StreamError>.Failure(new StreamError(StreamErrorCode.UnknownSensor)));

        public IAsyncEnumerable<Page<Reading>> PagesAsync(int size, CancellationToken cancellationToken = default) =>
            Items([new Page<Reading>(Enumerable.Range(1, size).Select(Reading).ToList(), null)], cancellationToken);

        public async Task<Summary> UploadAsync(
            IAsyncEnumerable<Reading> readings, CancellationToken cancellationToken = default)
        {
            long count = 0;
            await foreach (var _ in readings.WithCancellation(cancellationToken))
            {
                count++;
            }
            return new Summary(count);
        }

        public async Task<Result<Summary, StreamErrorCode>> UploadCheckedAsync(
            IAsyncEnumerable<Reading> readings, CancellationToken cancellationToken = default)
        {
            long count = 0;
            await foreach (var r in readings.WithCancellation(cancellationToken))
            {
                if (r.Sensor != "s1")
                {
                    return Result<Summary, StreamErrorCode>.Failure(StreamErrorCode.UnknownSensor);
                }
                count++;
            }
            return Result<Summary, StreamErrorCode>.Success(new Summary(count));
        }

        public IAsyncEnumerable<Reading> ReplayAsync(
            IdempotencyKey key, string sensor, CancellationToken cancellationToken = default) =>
            Items([Reading(9)], cancellationToken);

        public Task<Reading?> LatestAsync(string sensor, CancellationToken cancellationToken = default) =>
            Task.FromResult(sensor == "s1" ? Reading(5) : null);
    }

    [Fact]
    public async Task Every_streaming_form_is_implemented_and_called_through_the_interface()
    {
        ITelemetry t = new Fake();
        Assert.Equal(3, await t.WatchAsync("s1").CountAsync());
        Assert.Equal(2, await (await t.WatchCheckedAsync("s1", true)).Value.CountAsync());
        Assert.Equal(StreamErrorCode.UnknownSensor, (await t.WatchCheckedAsync("s2", null)).Error.Code);
        Assert.Equal(4, (await t.PagesAsync(4).SingleAsync()).Items.Count);
        Assert.Equal(5, (await t.UploadAsync(Items(Enumerable.Range(1, 5).Select(Reading)))).Count);
        Assert.Equal(
            StreamErrorCode.UnknownSensor,
            (await t.UploadCheckedAsync(Items([new Reading("s9", 1, null)]))).Error);
        Assert.Equal(9, (await t.ReplayAsync(new IdempotencyKey(Guid.NewGuid()), "s1").SingleAsync()).Value);
        Assert.Equal(5, (await t.LatestAsync("s1"))!.Value);
    }

    [Fact]
    public async Task A_server_stream_stops_when_its_token_is_cancelled()
    {
        using var cts = new CancellationTokenSource();
        var seen = 0;
        await Assert.ThrowsAnyAsync<OperationCanceledException>(async () =>
        {
            await foreach (var _ in new Fake().WatchAsync("s1", cts.Token))
            {
                seen++;
                await cts.CancelAsync();
            }
        });
        Assert.Equal(1, seen);
    }

    [Fact]
    public void A_server_streaming_command_carries_the_command_attribute()
    {
        var replay = typeof(ITelemetry).GetMethod(nameof(ITelemetry.ReplayAsync))!;
        Assert.NotNull(replay.GetCustomAttribute<CommandAttribute>());
        Assert.Null(typeof(ITelemetry).GetMethod(nameof(ITelemetry.WatchAsync))!.GetCustomAttribute<CommandAttribute>());
    }
}
