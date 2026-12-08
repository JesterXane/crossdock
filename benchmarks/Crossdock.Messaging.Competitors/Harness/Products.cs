using Crossdock.Messaging.Competitors.Products;

namespace Crossdock.Messaging.Competitors.Harness;

internal static class ProductCatalog
{
    public static readonly string[] Keys = ["ours-wal", "ours-delete", "masstransit", "wolverine", "brighter", "brighter-ecd10"];

    public static IProduct Create(string key, string directory, Recorder recorder) => key switch
    {
        "ours-wal" => new Ours(directory, Journal.Wal, recorder),
        "ours-delete" => new Ours(directory, Journal.Delete, recorder),
        "masstransit" => new MassTransitProduct(directory, recorder),
        "wolverine" => new WolverineProduct(directory, recorder),
        "brighter" => new BrighterProduct(directory, recorder),
        "brighter-ecd10" => new BrighterProduct(directory, recorder, TimeSpan.FromMilliseconds(10)),
        _ => throw new ArgumentException($"Unknown product '{key}'. Known: {string.Join(", ", Keys)}"),
    };
}
