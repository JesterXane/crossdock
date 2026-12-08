namespace Crossdock.Messaging.Competitors.Products;

/// <summary>
/// One product running the MSG 9 workload: a business write (one order row) that commits one event in the same
/// transaction, delivered to a handler that deduplicates through the product's inbox. The handler has no business effect.
/// </summary>
internal interface IProduct : IAsyncDisposable
{
    string Name { get; }

    /// <summary>Where the run's database files are.</summary>
    IReadOnlyList<string> DatabaseFiles { get; }

    /// <summary>What the skip measurement times, for the report.</summary>
    string SkipScope { get; }

    Task StartAsync();

    /// <summary>Writes the order and its event in one transaction; returns after the commit (and any post-commit send the product does in the call).</summary>
    Task WriteAsync(Guid orderId);

    /// <summary>The same order row, saved the product's plain way with no event (the overhead baseline).</summary>
    Task PlainWriteAsync(Guid orderId);

    /// <summary>Delivers the already-handled event of <paramref name="orderId"/> again; the product's skip hook signals the recorder.</summary>
    Task RedeliverAsync(Guid orderId);
}
