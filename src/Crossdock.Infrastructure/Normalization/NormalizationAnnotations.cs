using System.Linq.Expressions;
using System.Reflection;
using Microsoft.EntityFrameworkCore.Metadata;
using Microsoft.EntityFrameworkCore.Metadata.Builders;

namespace Crossdock.Infrastructure.Normalization;

/// <summary>A functional dependency X → Y declared on an entity type, by property name.</summary>
public sealed record FunctionalDependency(IReadOnlyList<string> Determinant, IReadOnlyList<string> Dependents);

/// <summary>A named way the application looks rows up, by property name. An index prefix must cover it.</summary>
public sealed record QueryPath(string Name, IReadOnlyList<string> Properties);

/// <summary>
/// Model annotations that state the normalization facts EF cannot infer.
/// The global normalization test (tests/Crossdock.Tests) reads them for every module's DbContext.
/// </summary>
public static class NormalizationAnnotations
{
    public const string Prefix = "Crossdock:";
    public const string FunctionalDependencyPrefix = Prefix + "FunctionalDependency:";
    public const string QueryPathPrefix = Prefix + "QueryPath:";
    public const string BusinessKeyPrefix = Prefix + "BusinessKey:";
    public const string NullableReason = Prefix + "NullableReason";
    public const string AtomicReason = Prefix + "AtomicReason";
    public const string CopyReason = Prefix + "CopyReason";

    private const char Separator = ',';

    /// <summary>Declares determinant → dependents. Each determinant must be a candidate key (the primary key or a unique index).</summary>
    public static EntityTypeBuilder<T> HasFunctionalDependency<T>(
        this EntityTypeBuilder<T> builder,
        Expression<Func<T, object?>> determinant,
        Expression<Func<T, object?>> dependents)
        where T : class
    {
        builder.HasFunctionalDependency(MemberNames(determinant), MemberNames(dependents));
        return builder;
    }

    public static EntityTypeBuilder HasFunctionalDependency(this EntityTypeBuilder builder, string[] determinant, string[] dependents)
    {
        if (determinant.Length == 0 || dependents.Length == 0)
            throw new ArgumentException("A functional dependency needs at least one determinant and one dependent property.");
        builder.HasAnnotation(FunctionalDependencyPrefix + Join(determinant), Join(dependents));
        return builder;
    }

    /// <summary>Declares a lookup path. An index (or the primary key) must start with these columns.</summary>
    public static EntityTypeBuilder<T> HasQueryPath<T>(this EntityTypeBuilder<T> builder, string name, Expression<Func<T, object?>> properties)
        where T : class
    {
        builder.HasQueryPath(name, MemberNames(properties));
        return builder;
    }

    public static EntityTypeBuilder HasQueryPath(this EntityTypeBuilder builder, string name, string[] properties)
    {
        ArgumentException.ThrowIfNullOrWhiteSpace(name);
        if (properties.Length == 0)
            throw new ArgumentException("A query path needs at least one property.");
        builder.HasAnnotation(QueryPathPrefix + name, Join(properties));
        return builder;
    }

    /// <summary>Declares a business key, such as a SKU or a GTIN. It must have a unique index on exactly these columns.</summary>
    public static EntityTypeBuilder<T> HasBusinessKey<T>(this EntityTypeBuilder<T> builder, Expression<Func<T, object?>> properties)
        where T : class
    {
        var names = Join(MemberNames(properties));
        builder.HasAnnotation(BusinessKeyPrefix + names, names);
        return builder;
    }

    /// <summary>The written reason a column may hold null. Without one, a nullable column fails the normalization test.</summary>
    public static PropertyBuilder<TProperty> IsNullableBecause<TProperty>(this PropertyBuilder<TProperty> builder, string reason)
    {
        ArgumentException.ThrowIfNullOrWhiteSpace(reason);
        builder.IsRequired(false).HasAnnotation(NullableReason, reason);
        return builder;
    }

    /// <summary>The written reason a string column whose name looks like a list (…List, …Csv, …Ids) holds one atomic value.</summary>
    public static PropertyBuilder<TProperty> IsAtomicBecause<TProperty>(this PropertyBuilder<TProperty> builder, string reason)
    {
        ArgumentException.ThrowIfNullOrWhiteSpace(reason);
        builder.HasAnnotation(AtomicReason, reason);
        return builder;
    }

    /// <summary>
    /// The written reason a column holds a copy of a fact stored in another table (for example so one unique index can cover
    /// it). Application code keeps the copy equal to its source; the reason says which source and why.
    /// </summary>
    public static PropertyBuilder<TProperty> IsCopiedBecause<TProperty>(this PropertyBuilder<TProperty> builder, string reason)
    {
        ArgumentException.ThrowIfNullOrWhiteSpace(reason);
        builder.HasAnnotation(CopyReason, reason);
        return builder;
    }

    public static IReadOnlyList<FunctionalDependency> GetFunctionalDependencies(this IReadOnlyEntityType entityType) =>
        entityType.GetAnnotations()
            .Where(a => a.Name.StartsWith(FunctionalDependencyPrefix, StringComparison.Ordinal))
            .Select(a => new FunctionalDependency(Split(a.Name[FunctionalDependencyPrefix.Length..]), Split((string)a.Value!)))
            .ToList();

    public static IReadOnlyList<QueryPath> GetQueryPaths(this IReadOnlyEntityType entityType) =>
        entityType.GetAnnotations()
            .Where(a => a.Name.StartsWith(QueryPathPrefix, StringComparison.Ordinal))
            .Select(a => new QueryPath(a.Name[QueryPathPrefix.Length..], Split((string)a.Value!)))
            .ToList();

    public static IReadOnlyList<IReadOnlyList<string>> GetBusinessKeys(this IReadOnlyEntityType entityType) =>
        entityType.GetAnnotations()
            .Where(a => a.Name.StartsWith(BusinessKeyPrefix, StringComparison.Ordinal))
            .Select(a => Split((string)a.Value!))
            .ToList();

    public static string? GetNullableReason(this IReadOnlyProperty property) => property.FindAnnotation(NullableReason)?.Value as string;

    public static string? GetAtomicReason(this IReadOnlyProperty property) => property.FindAnnotation(AtomicReason)?.Value as string;

    public static string? GetCopyReason(this IReadOnlyProperty property) => property.FindAnnotation(CopyReason)?.Value as string;

    private static string Join(IEnumerable<string> names) => string.Join(Separator, names);

    private static IReadOnlyList<string> Split(string value) => value.Split(Separator);

    // Accepts e => e.A and e => new { e.A, e.B }, like HasKey.
    private static string[] MemberNames<T>(Expression<Func<T, object?>> expression)
    {
        var body = expression.Body is UnaryExpression { NodeType: ExpressionType.Convert } convert ? convert.Operand : expression.Body;
        return body switch
        {
            MemberExpression member => [Name(member)],
            NewExpression create => create.Arguments.Select(a => a is MemberExpression m ? Name(m) : throw Invalid(expression)).ToArray(),
            _ => throw Invalid(expression),
        };

        static string Name(MemberExpression member) =>
            member.Member is PropertyInfo or FieldInfo ? member.Member.Name : throw new ArgumentException($"'{member}' is not a property.");
    }

    private static ArgumentException Invalid(LambdaExpression expression) =>
        new($"'{expression}' must be a property access (e => e.A) or an anonymous type of property accesses (e => new {{ e.A, e.B }}).");
}
