namespace Crossdock.Pim.Domain;

/// <summary>How a containing level states what it holds.</summary>
internal enum ContainmentKind
{
    /// <summary>A quantity of one contained level (pim_pack_level_contents). The role is in pim_contents_roles.</summary>
    Contents,

    /// <summary>Ti per layer × Hi layers of one contained level (pim_pallet_configs). The role is in pim_pallet_config_roles.</summary>
    PalletConfig,
}

/// <summary>
/// Which role may directly contain which, and how. Loaded from reference data (pim_contents_roles, pim_contents_rules,
/// pim_pallet_config_roles, pim_pallet_config_rules), so new rules are new rows, not new code. A role in neither roles
/// table contains nothing.
/// </summary>
internal sealed class ContainmentRules
{
    private readonly Dictionary<string, ContainmentKind> _kinds = new(StringComparer.Ordinal);
    private readonly Dictionary<string, SortedSet<string>> _allowed = new(StringComparer.Ordinal);

    public ContainmentRules(
        IEnumerable<string> contentsRoles,
        IEnumerable<(string Role, string ContainedRole)> contentsRules,
        IEnumerable<string> palletConfigRoles,
        IEnumerable<(string Role, string ContainedRole)> palletConfigRules)
    {
        AddRoles(contentsRoles, ContainmentKind.Contents);
        AddRoles(palletConfigRoles, ContainmentKind.PalletConfig);
        AddRules(contentsRules, ContainmentKind.Contents);
        AddRules(palletConfigRules, ContainmentKind.PalletConfig);
    }

    public ContainmentKind? KindOf(string role) => _kinds.TryGetValue(role, out var kind) ? kind : null;

    public IReadOnlyCollection<string> AllowedContents(string role) =>
        _allowed.TryGetValue(role, out var contained) ? contained : [];

    public bool Allows(string role, string containedRole) => _allowed.TryGetValue(role, out var contained) && contained.Contains(containedRole);

    // A role in both roles tables is broken reference data, not an expected failure.
    private void AddRoles(IEnumerable<string> roles, ContainmentKind kind)
    {
        foreach (var role in roles)
        {
            if (!_kinds.TryAdd(role, kind))
                throw new ArgumentException($"Role {role} is both a contents role and a pallet-config role.");
        }
    }

    private void AddRules(IEnumerable<(string Role, string ContainedRole)> rules, ContainmentKind kind)
    {
        foreach (var (role, contained) in rules)
        {
            if (KindOf(role) != kind)
                throw new ArgumentException($"A {kind} rule for {role} needs {role} to be a {kind} role.");
            if (!_allowed.TryGetValue(role, out var set))
                _allowed[role] = set = new SortedSet<string>(StringComparer.Ordinal);
            set.Add(contained);
        }
    }
}
