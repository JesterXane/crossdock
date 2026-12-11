using Crossdock.Kernel;
using Crossdock.Pim.Contracts;
using ConversionError = Crossdock.Kernel.Error<Crossdock.Pim.Contracts.ConversionErrorCode>;

namespace Crossdock.Pim.Domain;

/// <summary>What an INNER or CASE level directly contains, for example 12 BASE.</summary>
internal sealed record Containment(string ContainedRole, decimal Quantity);

/// <summary>A pallet of Ti units per layer and Hi layers of the contained level.</summary>
internal sealed record PalletPattern(string ContainedRole, int Ti, int Hi)
{
    public int Quantity => Ti * Hi;
}

/// <summary>One level of an item's pack hierarchy. A non-BASE level has exactly one of contents or a pallet pattern.</summary>
internal sealed record PackLevelNode(string Role, Containment? Contents = null, PalletPattern? Pallet = null, bool HasPackageType = false)
{
    public string? ContainedRole => Contents?.ContainedRole ?? Pallet?.ContainedRole;

    public decimal? ContainedQuantity => Contents?.Quantity ?? Pallet?.Quantity;
}

/// <summary>
/// An item's pack levels keyed by role. Quantities per level in BASE units are computed by walking the contents;
/// they are never stored.
/// </summary>
internal sealed class PackHierarchy
{
    private readonly IReadOnlyList<PackLevelNode> _levels;
    private readonly Dictionary<string, PackLevelNode> _byRole;

    public PackHierarchy(IEnumerable<PackLevelNode> levels)
    {
        _levels = levels.ToList();
        _byRole = _levels.GroupBy(l => l.Role, StringComparer.Ordinal).ToDictionary(g => g.Key, g => g.First(), StringComparer.Ordinal);
    }

    public IReadOnlyCollection<string> Roles => _byRole.Keys;

    public bool Has(string role) => _byRole.ContainsKey(role);

    /// <summary>Every rule the hierarchy breaks, checked against the containment rules. Empty when it is valid.</summary>
    public IReadOnlyList<string> Validate(ContainmentRules rules)
    {
        var errors = new List<string>();

        foreach (var duplicate in _levels.GroupBy(l => l.Role, StringComparer.Ordinal).Where(g => g.Count() > 1))
            errors.Add($"Level {duplicate.Key} appears {duplicate.Count()} times.");

        if (!_byRole.TryGetValue(LevelRoles.Base, out var baseLevel))
            errors.Add("The item has no BASE level.");
        else if (baseLevel.Contents is not null || baseLevel.Pallet is not null || baseLevel.HasPackageType)
            errors.Add("The BASE level cannot contain other levels or have a package type.");

        foreach (var level in _levels.Where(l => l.Role != LevelRoles.Base))
        {
            if ((level.Contents is null) == (level.Pallet is null))
            {
                errors.Add($"Level {level.Role} must have exactly one of contents or a pallet configuration.");
                continue;
            }

            switch (rules.KindOf(level.Role))
            {
                case null:
                    errors.Add($"Level {level.Role} cannot contain other levels.");
                    continue;
                case ContainmentKind.PalletConfig when level.Pallet is null:
                    errors.Add($"Level {level.Role} is described by a pallet configuration (Ti × Hi), not contents.");
                    break;
                case ContainmentKind.Contents when level.Contents is null:
                    errors.Add($"Level {level.Role} is described by contents (a quantity), not a pallet configuration.");
                    break;
            }

            if (level.ContainedRole != level.Role && !rules.Allows(level.Role, level.ContainedRole!))
            {
                var allowed = rules.AllowedContents(level.Role);
                errors.Add($"Level {level.Role} cannot contain {level.ContainedRole}; it may contain "
                    + (allowed.Count == 0 ? "nothing." : string.Join(" or ", allowed) + "."));
            }

            if (level.Contents is { Quantity: <= 0 })
                errors.Add($"Level {level.Role} must contain a quantity greater than zero.");
            if (level.Pallet is { } pallet && (pallet.Ti <= 0 || pallet.Hi <= 0))
                errors.Add($"Level {level.Role} must have Ti and Hi greater than zero.");
            if (level.ContainedRole == level.Role)
                errors.Add($"Level {level.Role} cannot contain itself.");
            else if (!Has(level.ContainedRole!))
                errors.Add($"Level {level.Role} contains {level.ContainedRole}, which the item does not have.");
        }

        if (errors.Count == 0)
        {
            foreach (var level in _levels)
            {
                if (!ReachesBase(level.Role))
                    errors.Add($"Level {level.Role} does not reach BASE; the hierarchy has a cycle.");
            }
        }

        return errors;
    }

    /// <summary>How many BASE units one unit of the level holds. The hierarchy must be valid.</summary>
    public decimal BaseUnitQuantity(string role)
    {
        var quantity = 1m;
        var visited = new HashSet<string>(StringComparer.Ordinal);
        var current = _byRole[role];
        while (current.Role != LevelRoles.Base)
        {
            if (!visited.Add(current.Role))
                throw new InvalidOperationException($"The pack hierarchy has a cycle at {current.Role}.");
            quantity *= current.ContainedQuantity!.Value;
            current = _byRole[current.ContainedRole!];
        }

        return quantity;
    }

    private bool ReachesBase(string role)
    {
        var visited = new HashSet<string>(StringComparer.Ordinal);
        var current = role;
        while (current != LevelRoles.Base)
        {
            if (!visited.Add(current) || !_byRole.TryGetValue(current, out var level) || level.ContainedRole is null)
                return false;
            current = level.ContainedRole;
        }

        return true;
    }
}

/// <summary>Converts quantities between two levels of one item.</summary>
internal static class PackConversion
{
    /// <summary>
    /// <paramref name="isKnownRole"/> says whether a code is a level role in the reference data.
    /// EA is accepted as an alias for BASE. Anything else is an unknown unit.
    /// </summary>
    public static Result<ConversionResult, ConversionError> Convert(
        Guid itemId, string sku, PackHierarchy hierarchy, Func<string, bool> isKnownRole, decimal quantity, string from, string to)
    {
        if (Resolve(from, hierarchy, isKnownRole, sku) is { } fromError)
            return Result<ConversionResult, ConversionError>.Failure(fromError);
        if (Resolve(to, hierarchy, isKnownRole, sku) is { } toError)
            return Result<ConversionResult, ConversionError>.Failure(toError);

        var fromRole = Canonical(from);
        var toRole = Canonical(to);

        try
        {
            var fromBase = hierarchy.BaseUnitQuantity(fromRole);
            var toBase = hierarchy.BaseUnitQuantity(toRole);
            var baseQuantity = quantity * fromBase;
            var converted = baseQuantity / toBase;
            var whole = decimal.Truncate(baseQuantity / toBase);
            var remainderInBase = baseQuantity - whole * toBase;
            var remainder = remainderInBase / fromBase;

            return Result<ConversionResult, ConversionError>.Success(new ConversionResult(
                new ItemId(itemId), sku, quantity, fromRole, toRole, converted, remainderInBase == 0, whole, remainder));
        }
        catch (OverflowException)
        {
            return Result<ConversionResult, ConversionError>.Failure(new ConversionError(
                ConversionErrorCode.QuantityOutOfRange, $"Converting {quantity} {from} to {to} is out of range."));
        }
    }

    private static string Canonical(string code) => code == LevelRoles.EachAlias ? LevelRoles.Base : code;

    private static ConversionError? Resolve(string code, PackHierarchy hierarchy, Func<string, bool> isKnownRole, string sku)
    {
        var role = Canonical(code);
        if (role != LevelRoles.Base && !isKnownRole(role))
            return new ConversionError(
                ConversionErrorCode.UnknownUnit,
                $"Unknown unit '{code}'. Use a pack level role (BASE, INNER, CASE, PALLET) or EA for BASE.");
        if (!hierarchy.Has(role))
            return new ConversionError(
                ConversionErrorCode.UnitNotSupportedByItem,
                $"Item {sku} has no {role} level. Its levels are {string.Join(", ", hierarchy.Roles.Order(StringComparer.Ordinal))}.");
        return null;
    }
}
