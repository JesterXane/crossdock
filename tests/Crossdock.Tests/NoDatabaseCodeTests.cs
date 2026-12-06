using System.Text.RegularExpressions;
using Microsoft.EntityFrameworkCore;
using Microsoft.EntityFrameworkCore.Infrastructure;
using Microsoft.EntityFrameworkCore.Migrations;

namespace Crossdock.Tests;

/// <summary>
/// Rule 6: no stored procedures, triggers, views or user-defined functions. The database holds tables, keys,
/// constraints and indexes only.
/// </summary>
public partial class NoDatabaseCodeTests
{
    public static TheoryData<string> Contexts => ModuleDbContexts.Names;

    [Theory]
    [MemberData(nameof(Contexts))]
    public void Migration_and_create_scripts_contain_no_database_code(string contextName)
    {
        using var context = ModuleDbContexts.Create(ModuleDbContexts.Find(contextName));

        var migrationScript = context.GetService<IMigrator>().GenerateScript();
        var createScript = context.Database.GenerateCreateScript();

        Assert.Contains("CREATE TABLE", migrationScript, StringComparison.Ordinal);
        Assert.Empty(DatabaseCode().Matches(migrationScript).Select(m => m.Value));
        Assert.Empty(DatabaseCode().Matches(createScript).Select(m => m.Value));
    }

    [Theory]
    [MemberData(nameof(Contexts))]
    public void The_model_maps_no_views_functions_or_SQL_queries(string contextName)
    {
        using var context = ModuleDbContexts.Create(ModuleDbContexts.Find(contextName));
        var model = ModuleDbContexts.DesignModel(context);

        Assert.Empty(model.GetDbFunctions());
        Assert.All(model.GetEntityTypes(), e =>
        {
            Assert.Null(e.GetViewName());
            Assert.Null(e.GetFunctionName());
            Assert.Null(e.GetSqlQuery());
        });
    }

    [Fact]
    public void No_source_file_registers_or_maps_database_code()
    {
        var sources = Directory.GetFiles(Path.Combine(RepoRoot.Find(), "src"), "*.cs", SearchOption.AllDirectories)
            .Where(p => !p.Contains($"{Path.DirectorySeparatorChar}obj{Path.DirectorySeparatorChar}", StringComparison.Ordinal)
                        && !p.Contains($"{Path.DirectorySeparatorChar}bin{Path.DirectorySeparatorChar}", StringComparison.Ordinal));

        var findings = sources
            .SelectMany(p => SourcePatterns().Matches(File.ReadAllText(p)).Select(m => $"{Path.GetRelativePath(RepoRoot.Find(), p)}: {m.Value}"))
            .ToList();

        Assert.True(findings.Count == 0, string.Join(Environment.NewLine, findings));
    }

    [GeneratedRegex(@"CREATE\s+(TEMP\s+|TEMPORARY\s+)?(TRIGGER|VIEW|PROCEDURE|PROC|FUNCTION)\b", RegexOptions.IgnoreCase)]
    private static partial Regex DatabaseCode();

    // SQLite user-defined functions are registered from C#; EF maps views, functions and raw SQL with these calls.
    [GeneratedRegex(@"\.(CreateFunction|CreateAggregate|CreateCollation|HasDbFunction|ToView|ToFunction|ToSqlQuery|Sql)\s*\(|CREATE\s+(TRIGGER|VIEW|PROCEDURE|FUNCTION)\b")]
    private static partial Regex SourcePatterns();
}
