using Crossdock.Infrastructure.ChangeLog;
using Crossdock.Infrastructure.Keys;
using Crossdock.Infrastructure.Normalization;
using Crossdock.Messaging.Data.Entities;
using Crossdock.Messaging.Storage;
using Crossdock.Messaging.Topics;
using Microsoft.EntityFrameworkCore;

namespace Crossdock.Messaging.Data;

/// <summary>
/// The Messaging module's database: broker metadata (topics, their log configuration, partitions and lineage). Every table is prefixed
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
    public DbSet<TopicPartitionBounds> TopicPartitionBounds => Set<TopicPartitionBounds>();
    public DbSet<TopicAutoscale> TopicAutoscales => Set<TopicAutoscale>();
    public DbSet<Partition> Partitions => Set<Partition>();
    public DbSet<PartitionSeal> PartitionSeals => Set<PartitionSeal>();
    public DbSet<PartitionLineage> PartitionLineage => Set<PartitionLineage>();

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

        modelBuilder.Entity<TopicPartitionBounds>(b =>
        {
            b.ToTable(Prefix + "topic_partition_bounds", t =>
            {
                t.HasCheckConstraint("CK_messaging_topic_partition_bounds_MinActive", "\"MinActive\" >= 1");
                t.HasCheckConstraint("CK_messaging_topic_partition_bounds_MaxActive", "\"MaxActive\" >= \"MinActive\"");
            });
            b.HasKey(e => e.TopicId);
            b.HasOne<Topic>().WithOne().HasForeignKey<TopicPartitionBounds>(e => e.TopicId).OnDelete(DeleteBehavior.Cascade);
            b.HasFunctionalDependency(e => e.TopicId, e => new { e.MinActive, e.MaxActive });
            b.HasQueryPath("by-topic", e => e.TopicId);
        });

        modelBuilder.Entity<TopicAutoscale>(b =>
        {
            b.ToTable(Prefix + "topic_autoscale", t =>
            {
                t.HasCheckConstraint("CK_messaging_topic_autoscale_WindowMs", $"\"WindowMs\" >= 1000 AND \"WindowMs\" <= {AutoscaleSettings.MaxWindowMs}");
                t.HasCheckConstraint("CK_messaging_topic_autoscale_SplitBytesPerSecond", "\"SplitBytesPerSecond\" > 0");
                t.HasCheckConstraint("CK_messaging_topic_autoscale_SplitMessagesPerSecond", "\"SplitMessagesPerSecond\" > 0");
                t.HasCheckConstraint("CK_messaging_topic_autoscale_SplitSustainMs", "\"SplitSustainMs\" >= 0");
                t.HasCheckConstraint("CK_messaging_topic_autoscale_MergeLoadRatio", "\"MergeLoadRatio\" > 0 AND \"MergeLoadRatio\" < 1");
                t.HasCheckConstraint("CK_messaging_topic_autoscale_MergeSustainMs", "\"MergeSustainMs\" >= 0");
                t.HasCheckConstraint("CK_messaging_topic_autoscale_CooldownMs", "\"CooldownMs\" >= 0");
                t.HasCheckConstraint("CK_messaging_topic_autoscale_HotKeyRatio", "\"HotKeyRatio\" > 0 AND \"HotKeyRatio\" <= 1");
                t.HasCheckConstraint("CK_messaging_topic_autoscale_MinSideRatio", "\"MinSideRatio\" >= 0 AND \"MinSideRatio\" <= 0.5");
                t.HasCheckConstraint("CK_messaging_topic_autoscale_MultiWayLoadFactor", "\"MultiWayLoadFactor\" >= 1");
                t.HasCheckConstraint("CK_messaging_topic_autoscale_MaxSplitWays", $"\"MaxSplitWays\" >= 2 AND \"MaxSplitWays\" <= {TopicCommands.MaxSplitWays}");
                t.HasCheckConstraint("CK_messaging_topic_autoscale_KeySampleSize", "\"KeySampleSize\" >= 1");
            });
            b.HasKey(e => e.TopicId);
            b.HasOne<Topic>().WithOne().HasForeignKey<TopicAutoscale>(e => e.TopicId).OnDelete(DeleteBehavior.Cascade);
            b.HasFunctionalDependency(
                e => e.TopicId,
                e => new
                {
                    e.WindowMs, e.SplitBytesPerSecond, e.SplitMessagesPerSecond, e.SplitSustainMs, e.MergeLoadRatio, e.MergeSustainMs,
                    e.CooldownMs, e.HotKeyRatio, e.MinSideRatio, e.MultiWayLoadFactor, e.MaxSplitWays, e.KeySampleSize,
                });
            b.HasQueryPath("by-topic", e => e.TopicId);
        });

        modelBuilder.Entity<Partition>(b =>
        {
            // Stored with the sign bit flipped, so the stored longs order like the unsigned hashes and the check holds.
            b.ToTable(Prefix + "partitions", t =>
                t.HasCheckConstraint("CK_messaging_partitions_HashRange", "\"HashStart\" <= \"HashEnd\""));
            b.HasKey(e => e.Id);
            b.Property(e => e.Id).HasUuidV7Generation();
            b.Property(e => e.HashStart).HasConversion(v => OrderedHash.ToStored(v), v => OrderedHash.FromStored(v));
            b.Property(e => e.HashEnd).HasConversion(v => OrderedHash.ToStored(v), v => OrderedHash.FromStored(v));
            b.HasOne<Topic>().WithMany().HasForeignKey(e => e.TopicId).OnDelete(DeleteBehavior.Cascade);
            b.HasIndex(e => e.TopicId);
            b.HasFunctionalDependency(e => e.Id, e => new { e.TopicId, e.HashStart, e.HashEnd, e.CreatedAt });
            b.HasQueryPath("by-id", e => e.Id);
            b.HasQueryPath("by-topic", e => e.TopicId);
        });

        modelBuilder.Entity<PartitionSeal>(b =>
        {
            b.ToTable(Prefix + "partition_seals", t =>
                t.HasCheckConstraint("CK_messaging_partition_seals_EndOffset", "\"EndOffset\" >= 0"));
            b.HasKey(e => e.PartitionId);
            b.HasOne<Partition>().WithOne().HasForeignKey<PartitionSeal>(e => e.PartitionId).OnDelete(DeleteBehavior.Cascade);
            b.HasFunctionalDependency(e => e.PartitionId, e => new { e.SealedAt, e.EndOffset });
            b.HasQueryPath("by-partition", e => e.PartitionId);
        });

        modelBuilder.Entity<PartitionLineage>(b =>
        {
            // All-key table: no non-key columns, so no functional dependency to declare beyond the key itself.
            b.ToTable(Prefix + "partition_lineage");
            b.HasKey(e => new { e.ChildId, e.ParentId });
            b.HasOne<Partition>().WithMany().HasForeignKey(e => e.ChildId).OnDelete(DeleteBehavior.Cascade);
            b.HasOne<Partition>().WithMany().HasForeignKey(e => e.ParentId).OnDelete(DeleteBehavior.Cascade);
            b.HasIndex(e => e.ParentId);
            b.HasQueryPath("by-child", e => e.ChildId);
            b.HasQueryPath("by-parent", e => e.ParentId);
        });
    }
}
