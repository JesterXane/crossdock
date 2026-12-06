using Microsoft.EntityFrameworkCore;
using Microsoft.EntityFrameworkCore.Design;

namespace Crossdock.Messaging.Data;

/// <summary>Lets dotnet-ef create the context to add migrations. It never connects to a real database.</summary>
internal sealed class MessagingDesignTimeDbContextFactory : IDesignTimeDbContextFactory<MessagingDbContext>
{
    public MessagingDbContext CreateDbContext(string[] args) =>
        new(new DbContextOptionsBuilder<MessagingDbContext>()
            .UseSqlite("Data Source=design-time.db", sqlite => sqlite.MigrationsHistoryTable(MessagingDbContext.MigrationsHistoryTable))
            .Options);
}
