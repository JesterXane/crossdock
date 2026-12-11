using Crossdock.Pim.Contracts;
using Crossdock.Pim.Domain;
using ConversionError = Crossdock.Kernel.Error<Crossdock.Pim.Contracts.ConversionErrorCode>;

namespace Crossdock.Pim.Tests;

public class PackConversionTests
{
    private static readonly HashSet<string> KnownRoles =
        [LevelRoles.Base, LevelRoles.Inner, LevelRoles.Case, LevelRoles.Pallet, LevelRoles.DisplayShipper, LevelRoles.DisplayReadyPallet, LevelRoles.TransportLoad];

    // each → case of 12 → pallet of 10 × 5 cases
    private static readonly PackHierarchy TwelvePack = new([
        new PackLevelNode(LevelRoles.Base),
        new PackLevelNode(LevelRoles.Case, new Containment(LevelRoles.Base, 12), HasPackageType: true),
        new PackLevelNode(LevelRoles.Pallet, Pallet: new PalletPattern(LevelRoles.Case, 10, 5), HasPackageType: true),
    ]);

    // each → inner of 100 → case of 10 inners → pallet of 16 × 6 cases
    private static readonly PackHierarchy InnerHundred = new([
        new PackLevelNode(LevelRoles.Base),
        new PackLevelNode(LevelRoles.Inner, new Containment(LevelRoles.Base, 100)),
        new PackLevelNode(LevelRoles.Case, new Containment(LevelRoles.Inner, 10)),
        new PackLevelNode(LevelRoles.Pallet, Pallet: new PalletPattern(LevelRoles.Case, 16, 6)),
    ]);

    private static readonly PackHierarchy EachOnly = new([new PackLevelNode(LevelRoles.Base)]);

    // each → case of 12 → pallet of 10 × 5 cases → transport load of 26 pallets
    private static readonly PackHierarchy TransportLoad = new([
        new PackLevelNode(LevelRoles.Base),
        new PackLevelNode(LevelRoles.Case, new Containment(LevelRoles.Base, 12)),
        new PackLevelNode(LevelRoles.Pallet, Pallet: new PalletPattern(LevelRoles.Case, 10, 5)),
        new PackLevelNode(LevelRoles.TransportLoad, new Containment(LevelRoles.Pallet, 26)),
    ]);

    [Fact]
    public void Three_cases_of_a_12_pack_equal_36_each()
    {
        var result = Convert(TwelvePack, 3, "CASE", "EA");

        Assert.True(result.IsSuccess, result.ToString());
        Assert.Equal(36m, result.Value.ConvertedQuantity);
        Assert.True(result.Value.IsWholeUnits);
        Assert.Equal(LevelRoles.Base, result.Value.ToLevelRoleCode);
    }

    [Fact]
    public void An_unknown_unit_fails_with_a_clear_error()
    {
        var result = Convert(TwelvePack, 3, "XCS", "EA");

        Assert.True(result.IsFailure);
        Assert.Equal(ConversionErrorCode.UnknownUnit, result.Error.Code);
        Assert.Contains("Unknown unit 'XCS'", result.Error.Message);
        Assert.Contains("BASE, INNER, CASE, PALLET", result.Error.Message);
    }

    [Fact]
    public void A_level_the_item_lacks_fails_as_not_supported()
    {
        var result = Convert(EachOnly, 1, "CASE", "BASE");

        Assert.True(result.IsFailure);
        Assert.Equal(ConversionErrorCode.UnitNotSupportedByItem, result.Error.Code);
        Assert.Contains("has no CASE level", result.Error.Message);
    }

    [Fact]
    public void Inner_to_case_to_pallet_chain_multiplies_through_every_level()
    {
        Assert.Equal(1_000m, Convert(InnerHundred, 1, "CASE", "BASE").Value.ConvertedQuantity);
        Assert.Equal(10m, Convert(InnerHundred, 1, "CASE", "INNER").Value.ConvertedQuantity);
        Assert.Equal(960m, Convert(InnerHundred, 1, "PALLET", "INNER").Value.ConvertedQuantity);
        Assert.Equal(96_000m, Convert(InnerHundred, 1, "PALLET", "EA").Value.ConvertedQuantity);
    }

    [Fact]
    public void A_pallet_holds_Ti_times_Hi_of_its_contained_level()
    {
        Assert.Equal(50m, Convert(TwelvePack, 1, "PALLET", "CASE").Value.ConvertedQuantity);
        Assert.Equal(600m, Convert(TwelvePack, 1, "PALLET", "BASE").Value.ConvertedQuantity);
    }

    [Fact]
    public void Converting_there_and_back_returns_the_original_quantity()
    {
        var there = Convert(InnerHundred, 7, "CASE", "EA").Value;
        var back = Convert(InnerHundred, there.ConvertedQuantity, "EA", "CASE").Value;

        Assert.Equal(7m, back.ConvertedQuantity);
        Assert.True(back.IsWholeUnits);
    }

    [Fact]
    public void A_fractional_result_is_returned_and_flagged_with_the_remainder()
    {
        var result = Convert(TwelvePack, 37, "EA", "CASE").Value;

        Assert.False(result.IsWholeUnits);
        Assert.Equal(3m, result.WholeQuantity);
        Assert.Equal(1m, result.Remainder);
        Assert.Equal(3.0833m, decimal.Round(result.ConvertedQuantity, 4));
    }

    [Fact]
    public void EA_is_an_alias_for_BASE_and_converting_a_level_to_itself_is_identity()
    {
        var result = Convert(TwelvePack, 5, "EA", "BASE").Value;

        Assert.Equal(5m, result.ConvertedQuantity);
        Assert.Equal(LevelRoles.Base, result.FromLevelRoleCode);
    }

    [Fact]
    public void A_transport_load_of_pallets_converts_to_eaches()
    {
        Assert.Empty(TransportLoad.Validate(Data.Seed.PimSeed.Rules));

        var result = Convert(TransportLoad, 2, "TRANSPORT_LOAD", "EA").Value;

        Assert.Equal(31_200m, result.ConvertedQuantity); // 2 × 26 pallets × 50 cases × 12
        Assert.Equal(52m, Convert(TransportLoad, 2, "TRANSPORT_LOAD", "PALLET").Value.ConvertedQuantity);
    }

    [Fact]
    public void A_pallet_of_inner_packs_converts_through_the_inners()
    {
        var palletOfInners = new PackHierarchy([
            new PackLevelNode(LevelRoles.Base),
            new PackLevelNode(LevelRoles.Inner, new Containment(LevelRoles.Base, 6)),
            new PackLevelNode(LevelRoles.Pallet, Pallet: new PalletPattern(LevelRoles.Inner, 40, 8)),
        ]);

        Assert.Empty(palletOfInners.Validate(Data.Seed.PimSeed.Rules));
        Assert.Equal(320m, Convert(palletOfInners, 1, "PALLET", "INNER").Value.ConvertedQuantity);
        Assert.Equal(1_920m, Convert(palletOfInners, 1, "PALLET", "EA").Value.ConvertedQuantity);
    }

    [Fact]
    public void A_pallet_of_loose_eaches_converts_by_Ti_times_Hi()
    {
        var palletOfEaches = new PackHierarchy([
            new PackLevelNode(LevelRoles.Base),
            new PackLevelNode(LevelRoles.Pallet, Pallet: new PalletPattern(LevelRoles.Base, 8, 4)),
        ]);

        Assert.Empty(palletOfEaches.Validate(Data.Seed.PimSeed.Rules));
        Assert.Equal(64m, Convert(palletOfEaches, 2, "PALLET", "EA").Value.ConvertedQuantity);
        Assert.Equal(0.5m, Convert(palletOfEaches, 16, "BASE", "PALLET").Value.ConvertedQuantity);
    }

    [Fact]
    public void An_overflowing_quantity_fails_as_out_of_range()
    {
        var result = Convert(InnerHundred, decimal.MaxValue, "PALLET", "EA");

        Assert.Equal(ConversionErrorCode.QuantityOutOfRange, result.Error.Code);
    }

    private static Kernel.Result<ConversionResult, ConversionError> Convert(PackHierarchy hierarchy, decimal quantity, string from, string to) =>
        PackConversion.Convert(Guid.CreateVersion7(), "TEST-1", hierarchy, KnownRoles.Contains, quantity, from, to);
}
