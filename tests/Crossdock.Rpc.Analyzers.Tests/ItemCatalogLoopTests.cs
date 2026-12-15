using System.Collections.Immutable;
using Crossdock.Pim.Contracts;
using Microsoft.CodeAnalysis;
using Microsoft.CodeAnalysis.CSharp;
using Microsoft.CodeAnalysis.Diagnostics;

namespace Crossdock.Rpc.Analyzers.Tests;

/// <summary>
/// ARCH 8's Done when: "a loop calling <c>GetBySkuAsync</c> fails the build". The code is compiled against the real
/// generated <see cref="IItemCatalog"/> (<c>src/Crossdock.Pim.Contracts/Pim.g.cs</c>), with the analyzer, and its
/// diagnostics are errors, which fail <c>dotnet build</c>.
/// </summary>
public sealed class ItemCatalogLoopTests
{
    private static readonly ImmutableArray<MetadataReference> References =
        ((string)AppContext.GetData("TRUSTED_PLATFORM_ASSEMBLIES")!)
            .Split(Path.PathSeparator)
            .Append(typeof(IItemCatalog).Assembly.Location)
            .Append(typeof(Crossdock.Kernel.BatchApiAttribute).Assembly.Location)
            .Distinct(StringComparer.Ordinal)
            .Select(p => (MetadataReference)MetadataReference.CreateFromFile(p))
            .ToImmutableArray();

    private static async Task<ImmutableArray<Diagnostic>> Diagnose(string statements)
    {
        var code = $$"""
            using System.Collections.Generic;
            using System.Threading.Tasks;
            using Crossdock.Pim.Contracts;

            public static class Orders
            {
                public static async Task Run(IItemCatalog catalog, IReadOnlyList<string> skus)
                {
            {{statements}}
                }
            }
            """;
        var compilation = CSharpCompilation.Create(
            "Orders",
            [CSharpSyntaxTree.ParseText(code)],
            References,
            new CSharpCompilationOptions(OutputKind.DynamicallyLinkedLibrary));
        var errors = compilation.GetDiagnostics().Where(d => d.Severity == DiagnosticSeverity.Error).ToList();
        Assert.True(errors.Count == 0, string.Join("\n", errors));
        return await compilation.WithAnalyzers([new ChattyCallAnalyzer()]).GetAnalyzerDiagnosticsAsync();
    }

    [Fact]
    public async Task A_loop_calling_GetBySkuAsync_is_a_build_error()
    {
        var d = Assert.Single(await Diagnose("        foreach (var sku in skus) { await catalog.GetBySkuAsync(sku); }"));
        Assert.Equal("CXRPC001", d.Id);
        Assert.Equal(DiagnosticSeverity.Error, d.Severity);
        Assert.Equal(
            "chatty call: IItemCatalog.GetBySkuAsync is called inside a loop; use a @batch method",
            d.GetMessage());
    }

    [Fact]
    public async Task The_batch_method_is_not_reported()
    {
        Assert.Empty(await Diagnose("        await catalog.GetManyBySkuAsync(skus);"));
    }
}
