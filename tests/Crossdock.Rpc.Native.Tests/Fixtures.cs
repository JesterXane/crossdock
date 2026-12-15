using System.Runtime.CompilerServices;

namespace Crossdock.Rpc.Native.Tests;

/// <summary>The item ids the Rust sample server knows (<c>arch/demos/arch-rpc-demo/src/sample.rs</c>), as in tests/Crossdock.Rpc.Tests' <c>Shop</c>.</summary>
internal static class Shop
{
    public const string Missing = "00000000-0000-0000-0000-000000000001";
    public const string Item = "0190f1b2-0000-7000-8000-000000000002";
}

/// <summary>Client-stream inputs.</summary>
internal static class Items
{
    public static async IAsyncEnumerable<T> Of<T>(IEnumerable<T> items, [EnumeratorCancellation] CancellationToken ct = default)
    {
        foreach (var i in items)
        {
            await Task.Yield();
            ct.ThrowIfCancellationRequested();
            yield return i;
        }
    }
}
