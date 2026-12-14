using System.Collections.Immutable;
using Microsoft.CodeAnalysis;
using Microsoft.CodeAnalysis.CSharp;
using Microsoft.CodeAnalysis.Diagnostics;

namespace Crossdock.Rpc.Analyzers.Tests;

/// <summary>
/// CXRPC001 and CXRPC002 (wiki ARCH-Contract-IDL-Format, "Chatty-interface checks at build time"), on a contract
/// shaped like the generated <c>IItemCatalog</c>: an interface marked <c>[GeneratedCode("arch-idlgen", …)]</c>, a
/// <c>[BatchApi]</c> method, and a generated client class that implements it.
/// </summary>
public sealed class ChattyCallAnalyzerTests
{
    private const string Contract = """
        using System.Collections.Generic;
        using System.Threading.Tasks;

        namespace Crossdock.Kernel
        {
            [System.AttributeUsage(System.AttributeTargets.Method)]
            public sealed class BatchApiAttribute : System.Attribute { }
        }

        namespace Shop
        {
            [System.CodeDom.Compiler.GeneratedCode("arch-idlgen", "1")]
            public interface ICatalog
            {
                Task<int> GetBySkuAsync(string sku);

                [Crossdock.Kernel.BatchApi]
                Task<int[]> GetManyBySkuAsync(IReadOnlyList<string> skus);
            }

            [System.CodeDom.Compiler.GeneratedCode("arch-idlgen", "1")]
            public sealed class CatalogClient : ICatalog
            {
                public Task<int> GetBySkuAsync(string sku) => Task.FromResult(0);
                public Task<int[]> GetManyBySkuAsync(IReadOnlyList<string> skus) => Task.FromResult(new int[0]);
            }

            // A hand-written interface: not a contract.
            public interface IPrices { Task<int> PriceAsync(string sku); }
        }
        """;

    private static readonly ImmutableArray<MetadataReference> References =
        ((string)AppContext.GetData("TRUSTED_PLATFORM_ASSEMBLIES")!)
            .Split(Path.PathSeparator)
            .Select(p => (MetadataReference)MetadataReference.CreateFromFile(p))
            .ToImmutableArray();

    /// <summary>The diagnostics the analyzer reports on <paramref name="body"/>, as "ID:line", with line 1 the body's first line.</summary>
    private static async Task<string[]> Diagnose(string body)
    {
        var code = "using System; using System.Linq; using System.Collections.Generic; using System.Threading.Tasks;\n"
            + "using System.Diagnostics.CodeAnalysis; using Shop;\n" + body;
        var compilation = CSharpCompilation.Create(
            "Test",
            [CSharpSyntaxTree.ParseText(Contract, path: "Contract.cs"), CSharpSyntaxTree.ParseText(code, path: "Code.cs")],
            References,
            new CSharpCompilationOptions(OutputKind.DynamicallyLinkedLibrary));
        var errors = compilation.GetDiagnostics().Where(d => d.Severity == DiagnosticSeverity.Error).ToList();
        Assert.True(errors.Count == 0, string.Join("\n", errors));
        var diagnostics = await compilation
            .WithAnalyzers([new ChattyCallAnalyzer()])
            .GetAnalyzerDiagnosticsAsync();
        return diagnostics
            .Select(d => $"{d.Id}:{d.Location.GetLineSpan().StartLinePosition.Line - 1}")
            .OrderBy(s => s, StringComparer.Ordinal)
            .ToArray();
    }

    private static string Method(string statements) => $$"""
        public static class Caller
        {
            public static async Task Run(ICatalog catalog, CatalogClient client, IPrices prices, List<string> skus)
            {
        {{statements}}
            }
        }
        """;

    [Fact]
    public async Task Every_loop_form_is_reported()
    {
        // Line 5 is the first statement: Method() puts four lines before it.
        var d = await Diagnose(Method("""
            foreach (var s in skus) { await catalog.GetBySkuAsync(s); }
            for (var i = 0; i < skus.Count; i++) { await catalog.GetBySkuAsync(skus[i]); }
            var n = 0; while (n++ < 3) { await catalog.GetBySkuAsync("a"); }
            do { await catalog.GetBySkuAsync("a"); } while (n-- > 0);
            await Task.WhenAll(skus.Select(s => catalog.GetBySkuAsync(s)));
            var q = from s in skus select catalog.GetBySkuAsync(s);
            await Task.WhenAll(skus.Select(catalog.GetBySkuAsync));
            foreach (var s in skus) { await client.GetBySkuAsync(s); }
            foreach (var s in skus) { _ = Task.Run(() => catalog.GetBySkuAsync(s)); }
            while (await catalog.GetBySkuAsync("a") > 0) { }
    """));
        Assert.Equal(
            ["CXRPC001:10", "CXRPC001:11", "CXRPC001:12", "CXRPC001:13", "CXRPC001:14", "CXRPC001:5", "CXRPC001:6",
             "CXRPC001:7", "CXRPC001:8", "CXRPC001:9"],
            d);
    }

    [Fact]
    public async Task The_message_names_the_contract_method()
    {
        var compilationBody = Method("        foreach (var s in skus) { await client.GetBySkuAsync(s); }\n");
        var code = "using System.Linq; using System.Collections.Generic; using System.Threading.Tasks; using Shop;\n" + compilationBody;
        var compilation = CSharpCompilation.Create(
            "Test",
            [CSharpSyntaxTree.ParseText(Contract), CSharpSyntaxTree.ParseText(code)],
            References,
            new CSharpCompilationOptions(OutputKind.DynamicallyLinkedLibrary));
        var d = Assert.Single(await compilation.WithAnalyzers([new ChattyCallAnalyzer()]).GetAnalyzerDiagnosticsAsync());
        Assert.Equal("chatty call: ICatalog.GetBySkuAsync is called inside a loop; use a @batch method", d.GetMessage());
        Assert.Equal(DiagnosticSeverity.Error, d.Severity);
    }

    [Fact]
    public async Task Not_reported()
    {
        var d = await Diagnose(Method("""
            await catalog.GetBySkuAsync("a");
            foreach (var s in skus) { await prices.PriceAsync(s); }
            foreach (var s in skus) { }
            await catalog.GetManyBySkuAsync(skus);
            foreach (var x in await catalog.GetManyBySkuAsync(skus)) { }
            foreach (var x in new[] { await catalog.GetBySkuAsync("a") }) { }
            for (var i = await catalog.GetBySkuAsync("a"); i < 3; i++) { }
            var q = from s in new[] { await catalog.GetBySkuAsync("a") } select s;
            foreach (var s in skus) { await client.GetManyBySkuAsync(new[] { s }); }
            foreach (var s in skus) { Local(); }
            async Task Local() => await catalog.GetBySkuAsync("a");
    """));
        Assert.Empty(d);
    }

    [Fact]
    public async Task An_implementation_calling_itself_is_not_reported()
    {
        var d = await Diagnose("""
            public sealed class Store : ICatalog
            {
                public Task<int> GetBySkuAsync(string sku) => Task.FromResult(1);

                public async Task<int[]> GetManyBySkuAsync(IReadOnlyList<string> skus)
                {
                    var all = new List<int>();
                    foreach (var s in skus) { all.Add(await GetBySkuAsync(s)); all.Add(await this.GetBySkuAsync(s)); }
                    return all.ToArray();
                }

                public async Task Other(ICatalog other, List<string> skus)
                {
                    foreach (var s in skus) { await other.GetBySkuAsync(s); }
                }
            }
            """);
        Assert.Equal(["CXRPC001:14"], d);
    }

    [Fact]
    public async Task A_suppression_needs_a_justification()
    {
        var d = await Diagnose("""
            public static class Caller
            {
                [SuppressMessage("Crossdock.Rpc", "CXRPC001", Justification = "One call per page of a cursor.")]
                public static async Task Paged(ICatalog c, List<string> pages) { foreach (var p in pages) { await c.GetBySkuAsync(p); } }

                [SuppressMessage("Crossdock.Rpc", "CXRPC001:Chatty")]
                public static async Task NoReason(ICatalog c, List<string> pages) { foreach (var p in pages) { await c.GetBySkuAsync(p); } }

                [SuppressMessage("Crossdock.Rpc", "CXRPC001", Justification = "  ")]
                public static async Task Blank(ICatalog c, List<string> pages) { foreach (var p in pages) { await c.GetBySkuAsync(p); } }

            #pragma warning disable CXRPC001
                public static async Task Pragma(ICatalog c, List<string> pages) { foreach (var p in pages) { await c.GetBySkuAsync(p); } }
            #pragma warning restore CXRPC001

                [SuppressMessage("Other", "CA1000")]
                public static void Unrelated() { }
            }
            """);
        // The suppressed calls are not reported; each suppression without a reason is.
        Assert.Equal(["CXRPC002:12", "CXRPC002:6", "CXRPC002:9"], d);
    }
}
