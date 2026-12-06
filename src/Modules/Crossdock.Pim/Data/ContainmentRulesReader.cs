using Crossdock.Pim.Domain;
using Microsoft.EntityFrameworkCore;

namespace Crossdock.Pim.Data;

/// <summary>Loads the containment rules from the four rule tables. Hierarchy validation uses these, never hard-coded rules.</summary>
internal static class ContainmentRulesReader
{
    public static async Task<ContainmentRules> LoadAsync(PimDbContext db, CancellationToken cancellationToken = default)
    {
        var contentsRoles = await db.ContentsRoles.AsNoTracking().Select(r => r.LevelRoleCode).ToListAsync(cancellationToken);
        var contentsRules = await db.ContentsRules.AsNoTracking().ToListAsync(cancellationToken);
        var palletRoles = await db.PalletConfigRoles.AsNoTracking().Select(r => r.LevelRoleCode).ToListAsync(cancellationToken);
        var palletRules = await db.PalletConfigRules.AsNoTracking().ToListAsync(cancellationToken);

        return new ContainmentRules(
            contentsRoles,
            contentsRules.Select(r => (r.LevelRoleCode, r.ContainedLevelRoleCode)),
            palletRoles,
            palletRules.Select(r => (r.LevelRoleCode, r.ContainedLevelRoleCode)));
    }
}
