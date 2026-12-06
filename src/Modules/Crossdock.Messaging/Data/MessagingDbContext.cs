using Crossdock.Infrastructure.ChangeLog;
using Crossdock.Infrastructure.Keys;
using Crossdock.Infrastructure.Normalization;
using Crossdock.Messaging.Data.Entities;
using Crossdock.Messaging.Storage;
using Crossdock.Messaging.Topics;
using Microsoft.EntityFrameworkCore;

namespace Crossdock.Messaging.Data;

/// <summary>
/// The Messaging module's database: broker metadata (topics and their log configuration). Every table is prefixed
/// messaging_, every table is in BCNF (functional dependencies declared below, checked by the global normalization test),
/// and no column is nullable. The segment logs are files, not tables, and are not change-logged; these tables are.
/// </summary>
internal sealed class MessagingDbContext(DbContextOptions<MessagingDbContext> options) : ChangeLoggedDbContext(options)
{
    public const string Prefix = "messaging_";
    public const string MigrationsHistoryTable = "messaging___EFMigrationsHistory";

    public override string TablePrefix => Prefix;

    public DbSet<CleanupPolicyDefinition> CleanupPolicies => Set<CleanupPolicyDefinition>();
    public DbSet<FsyncPolicyDefinition> FsyncPolicies => Set<FsyncPolicyDefinition>();
    public DbSet<Topic> Topics => Set<Topic>();
    public DbSet<TopicConfig> TopicConfigs => Set<TopicConfig>();
    public DbSet<TopicRetentionBytes> TopicRetentionBytes => Set<TopicRetentionBytes>();
    public DbSet<TopicFlushMessages> TopicFlushMessages => Set<TopicFlushMessages>();
    public DbSet<TopicFlushInterval> TopicFlushIntervals => Set<TopicFlushInterval>();

    protected override void OnModelCreating(ModelBuilder modelBuilder)
    {
        base.OnModelCreating(modelBuilder);

        modelBuilder.Entity<CleanupPolicyDefinition>(b =>
        {
            b.ToTable(Prefix + "cleanup_policies");
            b.HasKey(e => e.Code);
            b.HasFunctionalDependency(e => e.Code, e => e.Name);
            b.HasData(
                new CleanupPolicyDefinition { Code = PolicyCodes.Delete, Name = "Delete segments past retention" },
                new CleanupPolicyDefinition { Code = PolicyCodes.Compact, Name = "Compact: keep the latest record per key" },
                new CleanupPolicyDefinition { Code = PolicyCodes.DeleteAndCompact, Name = "Compact, and delete segments past retention" });
        });

        modelBuilder.Entity<FsyncPolicyDefinition>(b =>
        {
            b.ToTable(Prefix + "fsync_policies");
            b.HasKey(e => e.Code);
            b.HasFunctionalDependency(e => e.Code, e => e.Name);
            b.HasData(
                new FsyncPolicyDefinition { Code = PolicyCodes.FsyncOperatingSystem, Name = "Left to the operating system" },
                new FsyncPolicyDefinition { Code = PolicyCodes.FsyncOnAcknowledgement, Name = "Fsync before acknowledgement" },
                new FsyncPolicyDefinition { Code = PolicyCodes.FsyncPeriodic, Name = "Fsync every N messages or N milliseconds, whichever comes first" });
        });

        modelBuilder.Entity<Topic>(b =>
        {
            b.ToTable(Prefix + "topics");
            b.HasKey(e => e.Id);
            b.Property(e => e.Id).HasUuidV7Generation();
            b.Property(e => e.Name).HasMaxLength(TopicNames.MaxLength);
            b.HasIndex(e => e.Name).IsUnique();
            b.HasBusinessKey(e => e.Name);
            b.HasFunctionalDependency(e => e.Id, e => e.Name);
            b.HasFunctionalDependency(e => e.Name, e => e.Id);
            b.HasQueryPath("by-id", e => e.Id);
            b.HasQueryPath("by-name", e => e.Name);
        });

        modelBuilder.Entity<TopicConfig>(b =>
        {
            b.ToTable(Prefix + "topic_configs", t =>
            {
                t.HasCheckConstraint("CK_messaging_topic_configs_SegmentBytes", $"\"SegmentBytes\" >= {LogConfig.MinSegmentBytes}");
                t.HasCheckConstraint("CK_messaging_topic_configs_SegmentMs", "\"SegmentMs\" > 0");
                t.HasCheckConstraint("CK_messaging_topic_configs_IndexIntervalBytes", "\"IndexIntervalBytes\" >= 0");
                t.HasCheckConstraint("CK_messaging_topic_configs_RetentionMs", "\"RetentionMs\" > 0");
                t.HasCheckConstraint("CK_messaging_topic_configs_DeleteRetentionMs", "\"DeleteRetentionMs\" >= 0");
                t.HasCheckConstraint(
                    "CK_messaging_topic_configs_MinCleanableDirtyRatio", "\"MinCleanableDirtyRatio\" >= 0 AND \"MinCleanableDirtyRatio\" <= 1");
            });
            b.HasKey(e => e.TopicId);
            b.HasOne<Topic>().WithOne().HasForeignKey<TopicConfig>(e => e.TopicId).OnDelete(DeleteBehavior.Cascade);
            b.HasOne<CleanupPolicyDefinition>().WithMany().HasForeignKey(e => e.CleanupPolicyCode).OnDelete(DeleteBehavior.Restrict);
            b.HasOne<FsyncPolicyDefinition>().WithMany().HasForeignKey(e => e.FsyncPolicyCode).OnDelete(DeleteBehavior.Restrict);
            b.HasFunctionalDependency(
                e => e.TopicId,
                e => new
                {
                    e.SegmentBytes, e.SegmentMs, e.IndexIntervalBytes, e.RetentionMs, e.CleanupPolicyCode, e.DeleteRetentionMs,
                    e.MinCleanableDirtyRatio, e.FsyncPolicyCode,
                });
            b.HasQueryPath("by-topic", e => e.TopicId);
        });

        modelBuilder.Entity<TopicRetentionBytes>(b =>
        {
            b.ToTable(Prefix + "topic_retention_bytes", t =>
                t.HasCheckConstraint("CK_messaging_topic_retention_bytes_RetentionBytes", "\"RetentionBytes\" > 0"));
            b.HasKey(e => e.TopicId);
            b.HasOne<TopicConfig>().WithOne().HasForeignKey<TopicRetentionBytes>(e => e.TopicId).OnDelete(DeleteBehavior.Cascade);
            b.HasFunctionalDependency(e => e.TopicId, e => e.RetentionBytes);
            b.HasQueryPath("by-topic", e => e.TopicId);
        });

        modelBuilder.Entity<TopicFlushMessages>(b =>
        {
            b.ToTable(Prefix + "topic_flush_messages", t =>
                t.HasCheckConstraint("CK_messaging_topic_flush_messages_Messages", "\"Messages\" > 0"));
            b.HasKey(e => e.TopicId);
            b.HasOne<TopicConfig>().WithOne().HasForeignKey<TopicFlushMessages>(e => e.TopicId).OnDelete(DeleteBehavior.Cascade);
            b.HasFunctionalDependency(e => e.TopicId, e => e.Messages);
            b.HasQueryPath("by-topic", e => e.TopicId);
        });

        modelBuilder.Entity<TopicFlushInterval>(b =>
        {
            b.ToTable(Prefix + "topic_flush_intervals", t =>
                t.HasCheckConstraint("CK_messaging_topic_flush_intervals_IntervalMs", "\"IntervalMs\" > 0"));
            b.HasKey(e => e.TopicId);
            b.HasOne<TopicConfig>().WithOne().HasForeignKey<TopicFlushInterval>(e => e.TopicId).OnDelete(DeleteBehavior.Cascade);
            b.HasFunctionalDependency(e => e.TopicId, e => e.IntervalMs);
            b.HasQueryPath("by-topic", e => e.TopicId);
        });
    }
}
