namespace Crossdock.Pim.Data.Entities;

// Reference data, seeded by the migration. Codes are the primary keys.

/// <summary>What a unit measures: COUNT, MASS or LENGTH.</summary>
internal sealed class MeasureDimension
{
    public string Code { get; set; } = "";
    public string Name { get; set; } = "";
}

/// <summary>A unit of measure, coded with UN/CEFACT Recommendation 20 (for example EA, KGM, INH).</summary>
internal sealed class UnitOfMeasure
{
    public string Code { get; set; } = "";
    public string Name { get; set; } = "";
    public string DimensionCode { get; set; } = "";
}

/// <summary>A package type, coded with UN/CEFACT Recommendation 21 (for example XCS Case, XPX Pallet).</summary>
internal sealed class PackageType
{
    public string Code { get; set; } = "";
    public string Name { get; set; } = "";
}

/// <summary>A pack level role: BASE, INNER, CASE or PALLET.</summary>
internal sealed class PackLevelRole
{
    public string Code { get; set; } = "";
    public string Name { get; set; } = "";
}

/// <summary>An external code list, such as X12 element 355 or the GS1 GDSN trade item unit descriptor.</summary>
internal sealed class CodeScheme
{
    public string Code { get; set; } = "";
    public string Name { get; set; } = "";
}

internal sealed class Locale
{
    public string Code { get; set; } = "";
    public string Name { get; set; } = "";
}

/// <summary>Where a description is used: DEFAULT, or EDI documents.</summary>
internal sealed class Channel
{
    public string Code { get; set; } = "";
    public string Name { get; set; } = "";
}

/// <summary>Inbound mapping: an external code in a scheme version translates to one internal code. Many external codes may map to one internal code.</summary>
internal abstract class ExternalCodeMapping
{
    public string SchemeCode { get; set; } = "";
    public string SchemeVersion { get; set; } = "";
    public string ExternalCode { get; set; } = "";
    public string InternalCode { get; set; } = "";
}

/// <summary>Outbound mapping: the one external code to send for an internal code in a scheme version.</summary>
internal abstract class ExternalCodeOutbound
{
    public string SchemeCode { get; set; } = "";
    public string SchemeVersion { get; set; } = "";
    public string InternalCode { get; set; } = "";
    public string ExternalCode { get; set; } = "";
}

internal sealed class ExternalUnitCode : ExternalCodeMapping;

internal sealed class ExternalUnitOutbound : ExternalCodeOutbound;

internal sealed class ExternalPackageTypeCode : ExternalCodeMapping;

internal sealed class ExternalPackageTypeOutbound : ExternalCodeOutbound;

internal sealed class ExternalLevelRoleCode : ExternalCodeMapping;

internal sealed class ExternalLevelRoleOutbound : ExternalCodeOutbound;

// Which role may contain which. The kind of containment is expressed by which table a role is in, so there is no kind column.

/// <summary>A role whose levels hold a quantity of one contained level (pim_pack_level_contents).</summary>
internal sealed class ContentsRole
{
    public string LevelRoleCode { get; set; } = "";
}

/// <summary>A role whose levels hold Ti per layer × Hi layers of one contained level (pim_pallet_configs).</summary>
internal sealed class PalletConfigRole
{
    public string LevelRoleCode { get; set; } = "";
}

/// <summary>An allowed pair: a level of a contents role may directly contain a level with the contained role.</summary>
internal sealed class ContentsRule
{
    public string LevelRoleCode { get; set; } = "";
    public string ContainedLevelRoleCode { get; set; } = "";
}

/// <summary>An allowed pair: a level of a pallet-config role may be built from layers of the contained role.</summary>
internal sealed class PalletConfigRule
{
    public string LevelRoleCode { get; set; } = "";
    public string ContainedLevelRoleCode { get; set; } = "";
}
