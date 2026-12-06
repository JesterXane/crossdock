using Crossdock.Infrastructure.Normalization;
using Microsoft.EntityFrameworkCore;
using Microsoft.EntityFrameworkCore.Metadata.Conventions;

namespace Crossdock.Tests;

/// <summary>Rule 5: every table in every module is normalized. Runs on each module DbContext's design-time model.</summary>
public class NormalizationTests
{
    public static TheoryData<string> Contexts => ModuleDbContexts.Names;

    [Fact]
    public void At_least_the_PIM_module_has_a_DbContext()
    {
        Assert.Contains(ModuleDbContexts.All, t => t.FullName == "Crossdock.Pim.Data.PimDbContext");
    }

    [Theory]
    [MemberData(nameof(Contexts))]
    public void Every_table_in_every_module_passes_the_normalization_rules(string contextName)
    {
        using var context = ModuleDbContexts.Create(ModuleDbContexts.Find(contextName));

        var violations = NormalizationRules.Check(ModuleDbContexts.DesignModel(context));

        Assert.True(violations.Count == 0, string.Join(Environment.NewLine, violations));
    }

    // The checks themselves, against a model that breaks each rule on purpose.

    [Fact]
    public void A_non_key_determinant_fails_BCNF()
    {
        Assert.Contains(BadViolations(), v => v.StartsWith("bad_addresses:") && v.Contains("{ZipCode} -> {City}") && v.Contains("not in BCNF"));
    }

    [Fact]
    public void A_partial_key_determinant_fails()
    {
        Assert.Contains(BadViolations(), v => v.StartsWith("bad_order_lines:") && v.Contains("{OrderId} -> {ProductName}") && v.Contains("not a candidate key"));
    }

    [Fact]
    public void An_undeclared_non_key_column_fails()
    {
        Assert.Contains(BadViolations(), v => v.StartsWith("bad_undeclared:") && v.Contains("non-key column Name is not covered"));
    }

    [Fact]
    public void A_nullable_column_without_a_reason_fails_and_one_with_a_reason_passes()
    {
        var violations = BadViolations();
        Assert.Contains(violations, v => v.StartsWith("bad_undeclared:") && v.Contains("Nickname is nullable without a reason"));
        Assert.DoesNotContain(violations, v => v.Contains("Explained is nullable"));
    }

    [Fact]
    public void List_columns_fail_1NF()
    {
        var violations = BadViolations();
        Assert.Contains(violations, v => v.Contains("TagsCsv looks like a delimited list"));
        Assert.Contains(violations, v => v.Contains("Labels is a primitive collection"));
        Assert.DoesNotContain(violations, v => v.Contains("PickList"));
    }

    [Fact]
    public void A_JSON_owned_type_fails_1NF()
    {
        Assert.Contains(BadViolations(), v => v.Contains("owned type stored as JSON"));
    }

    [Fact]
    public void Missing_indexes_fail()
    {
        var violations = BadViolations();
        Assert.Contains(violations, v => v.StartsWith("bad_order_lines:") && v.Contains("foreign key (ProductId) has no index"));
        Assert.Contains(violations, v => v.StartsWith("bad_addresses:") && v.Contains("business key (Code) has no unique index"));
        Assert.Contains(violations, v => v.StartsWith("bad_addresses:") && v.Contains("query path 'by-city'"));
    }

    private static IReadOnlyList<string> BadViolations()
    {
        using var context = new BadContext();
        return NormalizationRules.Check(ModuleDbContexts.DesignModel(context));
    }

    private sealed class Address
    {
        public int Id { get; set; }
        public string Code { get; set; } = "";
        public string ZipCode { get; set; } = "";
        public string City { get; set; } = "";
    }

    private sealed class Product
    {
        public int Id { get; set; }
    }

    private sealed class OrderLine
    {
        public int OrderId { get; set; }
        public int LineNo { get; set; }
        public int ProductId { get; set; }
        public string ProductName { get; set; } = "";
    }

    private sealed class Undeclared
    {
        public int Id { get; set; }
        public string Name { get; set; } = "";
        public string? Nickname { get; set; }
        public string? Explained { get; set; }
        public string TagsCsv { get; set; } = "";
        public string PickList { get; set; } = "";
        public List<string> Labels { get; set; } = [];
        public Detail Detail { get; set; } = new();
    }

    private sealed class Detail
    {
        public string Note { get; set; } = "";
    }

    private sealed class BadContext : DbContext
    {
        protected override void OnConfiguring(DbContextOptionsBuilder optionsBuilder) =>
            optionsBuilder.UseSqlite("Data Source=unused.db");

        // Without this convention EF would add the missing foreign-key index by itself.
        protected override void ConfigureConventions(ModelConfigurationBuilder configurationBuilder) =>
            configurationBuilder.Conventions.Remove<ForeignKeyIndexConvention>();

        protected override void OnModelCreating(ModelBuilder modelBuilder)
        {
            modelBuilder.Entity<Address>(b =>
            {
                b.ToTable("bad_addresses");
                b.HasFunctionalDependency(e => e.Id, e => new { e.Code, e.ZipCode, e.City });
                b.HasFunctionalDependency(e => e.ZipCode, e => e.City);
                b.HasBusinessKey(e => e.Code);
                b.HasQueryPath("by-city", e => e.City);
            });

            modelBuilder.Entity<Product>(b =>
            {
                b.ToTable("bad_products");
                b.HasKey(e => e.Id);
            });

            modelBuilder.Entity<OrderLine>(b =>
            {
                b.ToTable("bad_order_lines");
                b.HasKey(e => new { e.OrderId, e.LineNo });
                b.HasOne<Product>().WithMany().HasForeignKey(e => e.ProductId);
                b.HasFunctionalDependency(e => new { e.OrderId, e.LineNo }, e => e.ProductId);
                b.HasFunctionalDependency(e => e.OrderId, e => e.ProductName);
            });

            modelBuilder.Entity<Undeclared>(b =>
            {
                b.ToTable("bad_undeclared");
                b.Property(e => e.Explained).IsNullableBecause("Test: a reason makes a nullable column acceptable.");
                b.Property(e => e.PickList).IsAtomicBecause("Test: the name of one pick list, not a list.");
                b.HasFunctionalDependency(e => e.Id, e => new { e.Nickname, e.Explained, e.TagsCsv, e.PickList, e.Labels });
                b.OwnsOne(e => e.Detail, d => d.ToJson());
            });
        }
    }
}
