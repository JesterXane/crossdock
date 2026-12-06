using Crossdock.Infrastructure.Normalization;
using Microsoft.EntityFrameworkCore;
using Microsoft.EntityFrameworkCore.Metadata;

namespace Crossdock.Tests;

/// <summary>
/// Rule 5, checked on an EF model. Returns one message per violation:
/// 1NF structure, declared functional dependencies (BCNF, which covers 2NF and 3NF), unexplained nullables and indexes.
/// </summary>
internal static class NormalizationRules
{
    private static readonly string[] ListLikeSuffixes = ["List", "Csv", "Ids"];

    public static IReadOnlyList<string> Check(IModel model)
    {
        var violations = new List<string>();
        foreach (var entityType in model.GetEntityTypes().OrderBy(e => e.GetTableName(), StringComparer.Ordinal))
            violations.AddRange(Check(entityType).Select(v => $"{entityType.GetTableName() ?? entityType.DisplayName()}: {v}"));
        return violations;
    }

    private static IEnumerable<string> Check(IEntityType entityType)
    {
        // 1. Structural 1NF
        var primaryKey = entityType.FindPrimaryKey();
        if (primaryKey is null)
        {
            yield return "has no primary key.";
            yield break;
        }

        if (entityType.IsOwned() && entityType.IsMappedToJson())
            yield return "is an owned type stored as JSON.";
        else if (entityType.IsMappedToJson())
            yield return "is mapped to a JSON column.";
        foreach (var complex in entityType.GetComplexProperties())
            yield return $"complex property {complex.Name} is not allowed; map it as its own table.";

        foreach (var property in entityType.GetProperties())
        {
            if (property.IsPrimitiveCollection)
                yield return $"{property.Name} is a primitive collection (a list in one column).";
            if (property.ClrType == typeof(string)
                && ListLikeSuffixes.Any(s => property.Name.EndsWith(s, StringComparison.Ordinal))
                && property.GetAtomicReason() is null)
                yield return $"{property.Name} looks like a delimited list; split it into rows or annotate it with IsAtomicBecause.";

            // 3. No unexplained nullables
            if (property.IsNullable && property.GetNullableReason() is null)
                yield return $"{property.Name} is nullable without a reason; move the optional fact to a subtype table or annotate it with IsNullableBecause.";
        }

        // 2. Declared functional dependencies
        var propertyNames = entityType.GetProperties().Select(p => p.Name).ToHashSet(StringComparer.Ordinal);
        var candidateKeys = CandidateKeys(entityType).ToList();
        var dependencies = entityType.GetFunctionalDependencies();

        foreach (var fd in dependencies)
        {
            var text = $"{{{string.Join(", ", fd.Determinant)}}} -> {{{string.Join(", ", fd.Dependents)}}}";
            foreach (var unknown in fd.Determinant.Concat(fd.Dependents).Where(n => !propertyNames.Contains(n)))
                yield return $"functional dependency {text} names unknown property {unknown}.";
            if (!candidateKeys.Any(k => k.SetEquals(fd.Determinant)))
                yield return $"functional dependency {text} has a determinant that is not a candidate key (not the primary key or a unique index); the table is not in BCNF.";
        }

        var prime = candidateKeys.SelectMany(k => k).ToHashSet(StringComparer.Ordinal);
        var covered = dependencies
            .Where(fd => candidateKeys.Any(k => k.SetEquals(fd.Determinant)))
            .SelectMany(fd => fd.Dependents)
            .ToHashSet(StringComparer.Ordinal);
        foreach (var name in propertyNames.Where(n => !prime.Contains(n) && !covered.Contains(n)).Order(StringComparer.Ordinal))
            yield return $"non-key column {name} is not covered by a functional dependency from a candidate key; declare it with HasFunctionalDependency.";

        // 4. Indexes
        var indexes = IndexColumnLists(entityType).ToList();

        foreach (var foreignKey in entityType.GetForeignKeys())
        {
            var columns = foreignKey.Properties.Select(p => p.Name).ToList();
            if (!indexes.Any(ix => ix.Take(columns.Count).SequenceEqual(columns)))
                yield return $"foreign key ({string.Join(", ", columns)}) has no index whose leading columns are the foreign key.";
        }

        foreach (var businessKey in entityType.GetBusinessKeys())
        {
            var hasUnique = entityType.GetIndexes().Any(ix => ix.IsUnique && ix.Properties.Select(p => p.Name).SequenceEqual(businessKey))
                || entityType.GetKeys().Any(k => k.Properties.Select(p => p.Name).SequenceEqual(businessKey));
            if (!hasUnique)
                yield return $"business key ({string.Join(", ", businessKey)}) has no unique index.";
        }

        foreach (var path in entityType.GetQueryPaths())
        {
            if (!indexes.Any(ix => ix.Count >= path.Properties.Count && ix.Take(path.Properties.Count).ToHashSet().SetEquals(path.Properties)))
                yield return $"query path '{path.Name}' ({string.Join(", ", path.Properties)}) is not covered by the leading columns of an index.";
        }
    }

    /// <summary>The primary key, alternate keys and unique indexes, as property-name sets.</summary>
    private static IEnumerable<HashSet<string>> CandidateKeys(IEntityType entityType) =>
        entityType.GetKeys().Select(k => k.Properties.Select(p => p.Name))
            .Concat(entityType.GetIndexes().Where(ix => ix.IsUnique).Select(ix => ix.Properties.Select(p => p.Name)))
            .Select(names => names.ToHashSet(StringComparer.Ordinal));

    /// <summary>Every index the table has, including the ones SQLite creates for the primary key and alternate keys.</summary>
    private static IEnumerable<IReadOnlyList<string>> IndexColumnLists(IEntityType entityType) =>
        entityType.GetKeys().Select(k => (IReadOnlyList<string>)k.Properties.Select(p => p.Name).ToList())
            .Concat(entityType.GetIndexes().Select(ix => (IReadOnlyList<string>)ix.Properties.Select(p => p.Name).ToList()));
}
