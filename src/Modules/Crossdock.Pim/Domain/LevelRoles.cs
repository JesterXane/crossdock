namespace Crossdock.Pim.Domain;

/// <summary>
/// Pack level role codes (pim_pack_level_roles). Every item has a BASE level, the each. Which role may contain which
/// is data (pim_pack_level_containment_rules), not code; these constants name the seeded roles.
/// </summary>
internal static class LevelRoles
{
    public const string Base = "BASE";
    public const string Inner = "INNER";
    public const string Case = "CASE";
    public const string Pallet = "PALLET";
    public const string DisplayShipper = "DISPLAY_SHIPPER";
    public const string DisplayReadyPallet = "DISPLAY_READY_PALLET";
    public const string TransportLoad = "TRANSPORT_LOAD";

    /// <summary>Accepted by conversions as another name for BASE.</summary>
    public const string EachAlias = "EA";
}
