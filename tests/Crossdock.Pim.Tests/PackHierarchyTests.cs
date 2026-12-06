using Crossdock.Pim.Data.Seed;
using Crossdock.Pim.Domain;

namespace Crossdock.Pim.Tests;

public class PackHierarchyTests
{
    private static readonly ContainmentRules Rules = PimSeed.Rules;

    [Fact]
    public void A_valid_hierarchy_has_no_errors_and_computes_base_quantities()
    {
        var hierarchy = new PackHierarchy([
            new PackLevelNode(LevelRoles.Base),
            new PackLevelNode(LevelRoles.Inner, new Containment(LevelRoles.Base, 6), HasPackageType: true),
            new PackLevelNode(LevelRoles.Case, new Containment(LevelRoles.Inner, 4), HasPackageType: true),
            new PackLevelNode(LevelRoles.Pallet, Pallet: new PalletPattern(LevelRoles.Case, 10, 10), HasPackageType: true),
        ]);

        Assert.Empty(hierarchy.Validate(Rules));
        Assert.Equal(1m, hierarchy.BaseUnitQuantity(LevelRoles.Base));
        Assert.Equal(6m, hierarchy.BaseUnitQuantity(LevelRoles.Inner));
        Assert.Equal(24m, hierarchy.BaseUnitQuantity(LevelRoles.Case));
        Assert.Equal(2_400m, hierarchy.BaseUnitQuantity(LevelRoles.Pallet));
    }

    [Fact]
    public void A_display_shipper_of_cases_is_valid()
    {
        var hierarchy = new PackHierarchy([
            new PackLevelNode(LevelRoles.Base),
            new PackLevelNode(LevelRoles.Case, new Containment(LevelRoles.Base, 12)),
            new PackLevelNode(LevelRoles.DisplayShipper, new Containment(LevelRoles.Case, 4)),
        ]);

        Assert.Empty(hierarchy.Validate(Rules));
        Assert.Equal(48m, hierarchy.BaseUnitQuantity(LevelRoles.DisplayShipper));
    }

    [Fact]
    public void A_display_ready_pallet_and_a_transport_load_of_both_pallet_kinds_are_valid()
    {
        var hierarchy = new PackHierarchy([
            new PackLevelNode(LevelRoles.Base),
            new PackLevelNode(LevelRoles.Case, new Containment(LevelRoles.Base, 12)),
            new PackLevelNode(LevelRoles.DisplayReadyPallet, Pallet: new PalletPattern(LevelRoles.Case, 6, 4)),
            new PackLevelNode(LevelRoles.TransportLoad, new Containment(LevelRoles.DisplayReadyPallet, 20)),
        ]);

        Assert.Empty(hierarchy.Validate(Rules));
        Assert.Equal(288m, hierarchy.BaseUnitQuantity(LevelRoles.DisplayReadyPallet));
        Assert.Equal(5_760m, hierarchy.BaseUnitQuantity(LevelRoles.TransportLoad));
    }

    [Fact]
    public void A_transport_load_of_eaches_is_rejected_with_the_allowed_contents()
    {
        var errors = new PackHierarchy([
            new PackLevelNode(LevelRoles.Base),
            new PackLevelNode(LevelRoles.TransportLoad, new Containment(LevelRoles.Base, 1000)),
        ]).Validate(Rules);

        Assert.Contains("Level TRANSPORT_LOAD cannot contain BASE; it may contain DISPLAY_READY_PALLET or PALLET.", errors);
    }

    [Fact]
    public void A_role_without_containment_rules_cannot_contain_anything()
    {
        var rules = new ContainmentRules([], [], [], []);
        var errors = new PackHierarchy([
            new PackLevelNode(LevelRoles.Base),
            new PackLevelNode(LevelRoles.Case, new Containment(LevelRoles.Base, 12)),
        ]).Validate(rules);

        Assert.Contains("Level CASE cannot contain other levels.", errors);
    }

    [Fact]
    public void A_role_cannot_be_both_a_contents_role_and_a_pallet_config_role()
    {
        var error = Assert.Throws<ArgumentException>(() => new ContainmentRules([LevelRoles.Pallet], [], [LevelRoles.Pallet], []));

        Assert.Contains("both a contents role and a pallet-config role", error.Message);
    }

    [Fact]
    public void An_item_without_a_BASE_level_is_invalid()
    {
        var errors = new PackHierarchy([new PackLevelNode(LevelRoles.Case, new Containment(LevelRoles.Inner, 2))]).Validate(Rules);

        Assert.Contains(errors, e => e.Contains("no BASE level"));
    }

    [Fact]
    public void A_duplicated_level_is_invalid()
    {
        var errors = new PackHierarchy([new PackLevelNode(LevelRoles.Base), new PackLevelNode(LevelRoles.Base)]).Validate(Rules);

        Assert.Contains(errors, e => e.Contains("appears 2 times"));
    }

    [Fact]
    public void A_non_BASE_level_needs_exactly_one_of_contents_or_pallet_config()
    {
        var neither = new PackHierarchy([new PackLevelNode(LevelRoles.Base), new PackLevelNode(LevelRoles.Case)]).Validate(Rules);
        var both = new PackHierarchy([
            new PackLevelNode(LevelRoles.Base),
            new PackLevelNode(LevelRoles.Case, new Containment(LevelRoles.Base, 2), new PalletPattern(LevelRoles.Base, 2, 2)),
        ]).Validate(Rules);

        Assert.Contains(neither, e => e.Contains("exactly one of contents or a pallet configuration"));
        Assert.Contains(both, e => e.Contains("exactly one of contents or a pallet configuration"));
    }

    [Fact]
    public void Each_role_uses_the_containment_kind_its_rules_give_it()
    {
        var caseAsPallet = new PackHierarchy([
            new PackLevelNode(LevelRoles.Base),
            new PackLevelNode(LevelRoles.Case, Pallet: new PalletPattern(LevelRoles.Base, 2, 2)),
        ]).Validate(Rules);
        var palletWithContents = new PackHierarchy([
            new PackLevelNode(LevelRoles.Base),
            new PackLevelNode(LevelRoles.Case, new Containment(LevelRoles.Base, 12)),
            new PackLevelNode(LevelRoles.Pallet, new Containment(LevelRoles.Case, 2)),
        ]).Validate(Rules);

        Assert.Contains("Level CASE is described by contents (a quantity), not a pallet configuration.", caseAsPallet);
        Assert.Contains("Level PALLET is described by a pallet configuration (Ti × Hi), not contents.", palletWithContents);
    }

    [Fact]
    public void A_cycle_that_never_reaches_BASE_is_invalid_even_when_the_rules_allow_it()
    {
        var cyclicRules = new ContainmentRules(
            [LevelRoles.Inner, LevelRoles.Case],
            [(LevelRoles.Inner, LevelRoles.Case), (LevelRoles.Case, LevelRoles.Inner)],
            [],
            []);
        var errors = new PackHierarchy([
            new PackLevelNode(LevelRoles.Base),
            new PackLevelNode(LevelRoles.Inner, new Containment(LevelRoles.Case, 2)),
            new PackLevelNode(LevelRoles.Case, new Containment(LevelRoles.Inner, 2)),
        ]).Validate(cyclicRules);

        Assert.Contains(errors, e => e.Contains("does not reach BASE"));
    }

    [Fact]
    public void Contents_must_point_at_an_existing_other_level_with_a_positive_quantity()
    {
        var errors = new PackHierarchy([
            new PackLevelNode(LevelRoles.Base),
            new PackLevelNode(LevelRoles.Case, new Containment(LevelRoles.Inner, 0)),
            new PackLevelNode(LevelRoles.Inner, new Containment(LevelRoles.Inner, 2)),
        ]).Validate(Rules);

        Assert.Contains(errors, e => e.Contains("greater than zero"));
        Assert.Contains(errors, e => e.Contains("cannot contain itself"));
    }

    [Fact]
    public void BASE_cannot_contain_anything_or_have_a_package_type()
    {
        var errors = new PackHierarchy([new PackLevelNode(LevelRoles.Base, HasPackageType: true)]).Validate(Rules);

        Assert.Contains(errors, e => e.Contains("BASE level cannot"));
    }
}
