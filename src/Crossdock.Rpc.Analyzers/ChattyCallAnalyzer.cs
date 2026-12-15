using System;
using System.Collections.Immutable;
using System.Linq;
using System.Threading;
using Microsoft.CodeAnalysis;
using Microsoft.CodeAnalysis.CSharp;
using Microsoft.CodeAnalysis.CSharp.Syntax;
using Microsoft.CodeAnalysis.Diagnostics;

namespace Crossdock.Rpc.Analyzers;

/// <summary>
/// The C# chatty-interface check (ARCH 8, JAM-675, decisions 7, 14, 34 and 36; wiki ARCH-Contract-IDL-Format,
/// "Chatty-interface checks at build time").
/// <list type="bullet">
/// <item><b>CXRPC001</b>: a call to a contract method inside a loop. A contract method is a method of an interface
/// <c>arch-idlgen</c> generated (<c>[GeneratedCode("arch-idlgen", …)]</c>), or a class method that implements one; a
/// method whose interface method carries <c>[BatchApi]</c> is exempt.</item>
/// <item><b>CXRPC002</b>: CXRPC001 suppressed without a reason: a <c>SuppressMessage</c> of it with no
/// <c>Justification</c>, or a <c>#pragma warning disable</c> of it.</item>
/// </list>
/// </summary>
[DiagnosticAnalyzer(LanguageNames.CSharp)]
public sealed class ChattyCallAnalyzer : DiagnosticAnalyzer
{
    public const string ChattyId = "CXRPC001";
    public const string SuppressionId = "CXRPC002";
    public const string Category = "Crossdock.Rpc";

    private const string GeneratedCodeAttribute = "System.CodeDom.Compiler.GeneratedCodeAttribute";
    private const string Generator = "arch-idlgen";
    private const string BatchApiAttribute = "Crossdock.Kernel.BatchApiAttribute";
    private const string SuppressMessageAttribute = "System.Diagnostics.CodeAnalysis.SuppressMessageAttribute";

    /// <summary>The LINQ classes whose lambda arguments count as loop bodies.</summary>
    private static readonly ImmutableHashSet<string> LinqTypes = ImmutableHashSet.Create(
        "System.Linq.Enumerable", "System.Linq.Queryable", "System.Linq.AsyncEnumerable");

    public static readonly DiagnosticDescriptor Chatty = new(
        ChattyId,
        "Contract method called inside a loop",
        "chatty call: {0}.{1} is called inside a loop; use a @batch method",
        Category,
        DiagnosticSeverity.Error,
        isEnabledByDefault: true,
        description: "Each call to a contract method may be a remote call. Calling one per item of a loop is a chatty interface: call a @batch method once for all the items instead (wiki ARCH-Contract-IDL-Format, \"Chatty-interface checks at build time\").");

    public static readonly DiagnosticDescriptor Suppression = new(
        SuppressionId,
        "CXRPC001 suppressed without a reason",
        "{0}",
        Category,
        DiagnosticSeverity.Error,
        isEnabledByDefault: true,
        description: "An allowed chatty call gives its reason: [SuppressMessage(\"Crossdock.Rpc\", \"CXRPC001\", Justification = \"...\")] (decision 36).");

    public override ImmutableArray<DiagnosticDescriptor> SupportedDiagnostics => ImmutableArray.Create(Chatty, Suppression);

    public override void Initialize(AnalysisContext context)
    {
        context.ConfigureGeneratedCodeAnalysis(GeneratedCodeAnalysisFlags.None);
        context.EnableConcurrentExecution();
        context.RegisterSyntaxNodeAction(AnalyzeInvocation, SyntaxKind.InvocationExpression);
        context.RegisterSyntaxNodeAction(AnalyzeMethodGroup, SyntaxKind.Argument);
        context.RegisterSyntaxNodeAction(AnalyzeAttribute, SyntaxKind.Attribute);
        context.RegisterSyntaxTreeAction(AnalyzePragmas);
    }

    private static void AnalyzeInvocation(SyntaxNodeAnalysisContext context)
    {
        var call = (InvocationExpressionSyntax)context.Node;
        if (OnSelf(call.Expression)
            || context.SemanticModel.GetSymbolInfo(call, context.CancellationToken).Symbol is not IMethodSymbol method
            || ContractMethod(method) is not { } contract
            || !InLoop(call, context.SemanticModel, context.CancellationToken))
        {
            return;
        }

        context.ReportDiagnostic(Diagnostic.Create(Chatty, call.GetLocation(), contract.ContainingType.Name, contract.Name));
    }

    /// <summary>A method group passed to a LINQ method, such as <c>skus.Select(catalog.GetBySkuAsync)</c>.</summary>
    private static void AnalyzeMethodGroup(SyntaxNodeAnalysisContext context)
    {
        var argument = (ArgumentSyntax)context.Node;
        if (argument.Expression is not (IdentifierNameSyntax or MemberAccessExpressionSyntax)
            || OnSelf(argument.Expression)
            || argument.Parent?.Parent is not InvocationExpressionSyntax outer
            || !IsLinq(outer, context.SemanticModel, context.CancellationToken))
        {
            return;
        }

        var info = context.SemanticModel.GetSymbolInfo(argument.Expression, context.CancellationToken);
        var symbol = info.Symbol ?? (info.CandidateSymbols.Length == 1 ? info.CandidateSymbols[0] : null);
        if (symbol is IMethodSymbol method
            && context.SemanticModel.GetTypeInfo(argument.Expression, context.CancellationToken).Type is null
            && ContractMethod(method) is { } contract)
        {
            context.ReportDiagnostic(Diagnostic.Create(Chatty, argument.GetLocation(), contract.ContainingType.Name, contract.Name));
        }
    }

    private static void AnalyzeAttribute(SyntaxNodeAnalysisContext context)
    {
        var attribute = (AttributeSyntax)context.Node;
        var model = context.SemanticModel;
        if (model.GetSymbolInfo(attribute, context.CancellationToken).Symbol is not IMethodSymbol ctor
            || ctor.ContainingType.ToDisplayString() != SuppressMessageAttribute
            || attribute.ArgumentList is not { } args)
        {
            return;
        }

        var positional = args.Arguments.Where(a => a.NameEquals is null && a.NameColon is null).ToList();
        if (positional.Count < 2
            || model.GetConstantValue(positional[1].Expression, context.CancellationToken).Value is not string id
            || !(id == ChattyId || id.StartsWith(ChattyId + ":", StringComparison.Ordinal)))
        {
            return;
        }

        var justification = args.Arguments.FirstOrDefault(a => a.NameEquals?.Name.Identifier.Text == "Justification");
        var reason = justification is null ? null : model.GetConstantValue(justification.Expression, context.CancellationToken).Value as string;
        if (string.IsNullOrWhiteSpace(reason))
        {
            context.ReportDiagnostic(Diagnostic.Create(
                Suppression,
                attribute.GetLocation(),
                "CXRPC001 is suppressed without a reason: give the SuppressMessage a Justification"));
        }
    }

    private static void AnalyzePragmas(SyntaxTreeAnalysisContext context)
    {
        var root = context.Tree.GetRoot(context.CancellationToken);
        foreach (var trivia in root.DescendantTrivia(descendIntoTrivia: true))
        {
            if (trivia.GetStructure() is PragmaWarningDirectiveTriviaSyntax pragma
                && pragma.DisableOrRestoreKeyword.IsKind(SyntaxKind.DisableKeyword)
                && pragma.ErrorCodes.Any(c => c is IdentifierNameSyntax { Identifier.Text: ChattyId }))
            {
                context.ReportDiagnostic(Diagnostic.Create(
                    Suppression,
                    pragma.GetLocation(),
                    "#pragma warning disable CXRPC001 gives no reason: use [SuppressMessage(\"Crossdock.Rpc\", \"CXRPC001\", Justification = \"...\")]"));
            }
        }
    }

    /// <summary>
    /// Whether the call's receiver is the object itself (<c>GetAsync(…)</c>, <c>this.GetAsync(…)</c> or
    /// <c>base.GetAsync(…)</c>): an implementation calling its own method, never a remote call.
    /// </summary>
    private static bool OnSelf(ExpressionSyntax target) => target switch
    {
        IdentifierNameSyntax or GenericNameSyntax => true,
        MemberAccessExpressionSyntax { Expression: ThisExpressionSyntax or BaseExpressionSyntax } => true,
        _ => false,
    };

    /// <summary>
    /// The generated contract interface method <paramref name="method"/> is or implements, unless it is
    /// <c>[BatchApi]</c>; otherwise null.
    /// </summary>
    internal static IMethodSymbol? ContractMethod(IMethodSymbol method)
    {
        method = method.ReducedFrom ?? method;
        var definition = method.OriginalDefinition;
        var type = definition.ContainingType;
        if (type is null)
        {
            return null;
        }

        if (type.TypeKind == TypeKind.Interface)
        {
            return IsContract(type) && !IsBatch(definition) ? definition : null;
        }

        foreach (var contract in type.AllInterfaces.Where(IsContract))
        {
            foreach (var member in contract.GetMembers().OfType<IMethodSymbol>())
            {
                if (SymbolEqualityComparer.Default.Equals(type.FindImplementationForInterfaceMember(member), definition))
                {
                    return IsBatch(member) ? null : member;
                }
            }
        }

        return null;
    }

    private static bool IsContract(INamedTypeSymbol type) =>
        type.TypeKind == TypeKind.Interface
        && type.OriginalDefinition.GetAttributes().Any(a =>
            a.AttributeClass?.ToDisplayString() == GeneratedCodeAttribute
            && a.ConstructorArguments.Length > 0
            && a.ConstructorArguments[0].Value is Generator);

    private static bool IsBatch(IMethodSymbol method) =>
        method.GetAttributes().Any(a => a.AttributeClass?.ToDisplayString() == BatchApiAttribute);

    /// <summary>
    /// Whether <paramref name="node"/> runs once per iteration of a loop: walking its ancestors up to the enclosing
    /// member or local function, it sits in a <c>for</c> loop's body, condition or incrementors; a <c>foreach</c>'s
    /// body; a <c>while</c> or <c>do</c> loop's body or condition; a lambda passed to a LINQ method; or a query
    /// expression's clauses after its first <c>from</c>.
    /// </summary>
    internal static bool InLoop(SyntaxNode node, SemanticModel model, CancellationToken cancellationToken)
    {
        var child = node;
        for (var parent = node.Parent; parent is not null; child = parent, parent = parent.Parent)
        {
            switch (parent)
            {
                case MemberDeclarationSyntax or LocalFunctionStatementSyntax:
                    return false;
                case ForStatementSyntax f when child == f.Statement || child == f.Condition || f.Incrementors.Contains(child):
                case CommonForEachStatementSyntax e when child == e.Statement:
                case WhileStatementSyntax w when child == w.Statement || child == w.Condition:
                case DoStatementSyntax d when child == d.Statement || child == d.Condition:
                    return true;
                case AnonymousFunctionExpressionSyntax lambda
                    when lambda.Parent is ArgumentSyntax { Parent.Parent: InvocationExpressionSyntax outer }
                        && IsLinq(outer, model, cancellationToken):
                    return true;
                case QueryExpressionSyntax query when child == query.Body:
                    // Every clause after the first from runs per element; the first from's source runs once.
                    return true;
            }
        }

        return false;
    }

    private static bool IsLinq(InvocationExpressionSyntax call, SemanticModel model, CancellationToken cancellationToken)
    {
        var info = model.GetSymbolInfo(call, cancellationToken);
        var symbol = info.Symbol ?? info.CandidateSymbols.FirstOrDefault();
        return symbol is IMethodSymbol m
            && LinqTypes.Contains((m.ReducedFrom ?? m).ContainingType.ToDisplayString());
    }
}
