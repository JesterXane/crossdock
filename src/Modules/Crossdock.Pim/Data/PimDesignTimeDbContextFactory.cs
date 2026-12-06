using Microsoft.EntityFrameworkCore;
using Microsoft.EntityFrameworkCore.Design;

namespace Crossdock.Pim.Data;

/// <summary>Lets dotnet-ef create the context to add migrations. It never connects to a real database.</summary>
internal sealed class PimDesignTimeDbContextFactory : IDesignTimeDbContextFactory<PimDbContext>
{
    public PimDbContext CreateDbContext(string[] args) =>
        new(new DbContextOptionsBuilder<PimDbContext>()
            .UseSqlite("Data Source=design-time.db", sqlite => sqlite.MigrationsHistoryTable(PimDbContext.MigrationsHistoryTable))
            .Options);
}
